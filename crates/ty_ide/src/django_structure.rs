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
//! that resolves to django's own `register`, and a value the settings hold is what the checker
//! says the settings module binds, followed through the imports that bring it in
//!
//! what cannot be told is left out rather than guessed: an app whose config cannot be decided, a
//! model that may or may not be abstract, a field django may or may not give a model, a relation
//! whose target cannot be read, and a type the field class does not declare (django's own source
//! declares none; django-stubs do)

use compact_str::{CompactString, ToCompactString};
use ruff_db::files::File;
use ruff_db::parsed::parsed_module;
use ruff_db::source::source_text;
use ruff_db::system::{SystemPath, SystemPathBuf};
use ruff_python_ast::statement_visitor::{StatementVisitor, walk_stmt};
use ruff_python_ast::visitor::{Visitor, walk_expr};
use ruff_python_ast::{self as ast, Expr, Stmt};
use ruff_text_size::{Ranged, TextRange};
use rustc_hash::{FxHashMap, FxHashSet};
use ty_module_resolver::{
    ImportingFile, Module, ModuleName, file_to_module, resolve_module_for_import_from,
    resolve_real_module,
};
use ty_project::Db;
use ty_python_core::definition::{Definition, DefinitionKind};
use ty_python_semantic::django_settings as settings_source;
use ty_python_semantic::types::ide_support::{
    ClassAttributeValue, DjangoMetaString, DjangoModelField, DjangoRelation, DjangoRelationKind,
    DjangoRelationTarget, ImportAliasResolution, ResolvedDefinition, class_attribute_value,
    class_definition_mro, definitions_for_attribute, definitions_for_bin_op,
    django_model_structure, django_module_models, module_global_classes, module_global_definition,
    module_global_is_unbound, reads_module_implicit_global, string_literal_value,
};
use ty_python_semantic::{HasDefinition, SemanticModel, with_display_for_file};

use crate::NavigationTarget;
use crate::declaration::declaration;
use crate::django_template::{django_settings_naming, resolve_django_template};
use crate::endpoints::{callee, django_routes, single_definition};
use crate::goto::{GotoTarget, navigation_target};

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
const INLINE_MODEL_ADMIN: &str = "django.contrib.admin.options.InlineModelAdmin";
const BASE_FORM: &str = "django.forms.forms.BaseForm";
const BASE_SERIALIZER: &str = "rest_framework.serializers.BaseSerializer";

/// the functions and methods django registers with, by their qualified names
const SITE_REGISTER: &str = "django.contrib.admin.sites.AdminSite.register";
const SITE_UNREGISTER: &str = "django.contrib.admin.sites.AdminSite.unregister";
const REGISTER_DECORATOR: &str = "django.contrib.admin.decorators.register";
const RECEIVER_DECORATOR: &str = "django.dispatch.dispatcher.receiver";
/// django's `connect` methods: `Signal`'s, and the `ModelSignal` override its model signals use
const SIGNAL_CONNECTS: [&str; 2] = [
    "django.dispatch.dispatcher.Signal.connect",
    "django.db.models.signals.ModelSignal.connect",
];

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

/// the path operations a settings module builds a database file's path with
const PATH_CLASS: &str = "pathlib.Path";
const PATH_DIVIDE: &str = "pathlib.PurePath.__truediv__";
const PATH_PARENT: &str = "pathlib.PurePath.parent";
const PATH_RESOLVE: &str = "pathlib.Path.resolve";
const PATH_ABSOLUTE: &str = "pathlib.Path.absolute";
const OS_PATH_MODULES: [&str; 2] = ["posixpath", "ntpath"];

/// the package django's own management commands are modules of
const CORE_COMMANDS: &str = "django.core.management.commands";
/// what `get_commands` names the app of django's own commands
const CORE_COMMANDS_APP: &str = "django";
/// the module an app's models are in, and the one the admin's autodiscovery imports
const MODELS_MODULE: &str = "models";
const ADMIN_MODULE: &str = "admin";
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
    pub abstract_model: bool,
    pub proxy: bool,
    pub fields: Vec<DjangoFieldStructure>,
    /// the admin classes registering it
    pub admins: Vec<StructureSymbol>,
    /// whether it is registered with the admin at all
    pub in_admin: bool,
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
    /// the templates it renders, each by the name it is written as
    pub templates: Vec<StructureSymbol>,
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
    let facts = settings_facts(db, settings);
    let importing = ImportingFile::File(settings, settings_file.resolver_environment(db));

    let urlconf = facts
        .root_urlconf
        .as_deref()
        .and_then(|name| resolve_real(db, importing, name));
    let apps: Vec<App<'_>> = facts
        .installed_apps
        .iter()
        .filter_map(|entry| App::resolve(db, importing, entry))
        .collect();

    let structure = Structure {
        db,
        settings,
        importing,
        apps: &apps,
        project_files: project_modules(db),
    };
    let registry = structure.registry();
    let views = structure.views(urlconf);
    let receivers = structure.receivers();

    let mut app_structures: Vec<DjangoAppStructure> =
        apps.iter().map(|app| structure.app(app)).collect();
    let all_models = structure.models();
    let index = ModelIndex::new(&all_models);
    for model in &all_models {
        let Some(app) = apps.iter().position(|app| app.label == model.label) else {
            continue;
        };
        let rendered = structure.model(model, &index, &registry);
        app_structures[app].models.push(rendered);
    }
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

    Some(DjangoProjectStructure {
        settings: StructureSymbol {
            name: settings_name,
            target: file_target(settings),
        },
        urlconf: urlconf.map(|file| StructureSymbol {
            name: facts
                .root_urlconf
                .as_deref()
                .unwrap_or_default()
                .to_string(),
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
        commands: structure.commands(),
        databases: facts
            .databases
            .iter()
            .map(|database| database.structure(db))
            .collect(),
        apps: app_structures,
    })
}

/// an installed app, resolved as django's `AppConfig.create` resolves its entry
struct App<'db> {
    label: String,
    name: String,
    config: Option<Definition<'db>>,
    /// the app's package
    module: Option<Module<'db>>,
    external: bool,
}

impl<'db> App<'db> {
    /// the app an `INSTALLED_APPS` entry installs: the entry names its package, whose `apps`
    /// submodule may hold the config, or names a config class itself. `None` where which config
    /// django takes, and so the app's label, can't be told
    fn resolve(db: &'db dyn Db, importing: ImportingFile<'db>, entry: &str) -> Option<Self> {
        let found = resolve_module_named(db, importing, entry).map(|module| {
            let choice = match resolve_module_named(db, importing, &format!("{entry}.apps")) {
                Some(apps) => default_app_config(db, apps),
                None => AppConfigChoice::Base,
            };
            (choice, module)
        });
        let (config, module) = match found {
            Some((AppConfigChoice::Class(config), module)) => (Some(config), Some(module)),
            Some((AppConfigChoice::Base, module)) => (None, Some(module)),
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
                (Some(class), None)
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

/// what the admin registrations of the project add up to
#[derive(Default)]
struct Registry {
    /// each model registered, by `module.Class`, with the admin class registering it, `None` for
    /// django's default
    registered: FxHashMap<CompactString, Option<AdminRef>>,
    /// whether every registration was read in full
    complete: bool,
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

    /// every model django has registered once it is set up: those made by the modules setting it
    /// up imports, each installed app's `models` module and, where the admin's autodiscovery
    /// runs, each of the project's apps' `admin` module, and by the modules of installed apps
    /// those import, in the order python runs them
    ///
    /// an import is followed into a module of the project's, or of the importing module's own
    /// app: an installed package's modules import a great deal of django besides its models, all
    /// of which would otherwise be read, and an installed app makes its models in its own package
    fn models(&self) -> Vec<Model<'db>> {
        let db = self.db;
        let autodiscovers = self.apps.iter().any(|app| {
            app.config
                .is_some_and(|config| is_class_of(db, config, ADMIN_CONFIG))
        });
        let mut roots: Vec<Module<'db>> = self
            .apps
            .iter()
            .filter_map(|app| {
                resolve_module_named(db, self.importing, &format!("{}.{MODELS_MODULE}", app.name))
            })
            .collect();
        if autodiscovers {
            roots.extend(
                self.apps
                    .iter()
                    .filter(|app| !app.external)
                    .filter_map(|app| {
                        resolve_module_named(
                            db,
                            self.importing,
                            &format!("{}.{ADMIN_MODULE}", app.name),
                        )
                    }),
            );
        }
        let mut found = Vec::new();
        let mut seen = FxHashSet::default();
        for file in self.imported_from(roots) {
            for definition in django_module_models(db, db.program_file(file)) {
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

    /// the files of `roots` and of the modules importing them runs that [`Self::models`] follows
    /// an import into, each root first, in the order they run
    fn imported_from(&self, roots: Vec<Module<'db>>) -> Vec<File> {
        let db = self.db;
        let mut found = Vec::new();
        for root in roots {
            let mut pending = vec![root];
            while let Some(module) = pending.pop() {
                let Some(file) = module.file(db) else {
                    continue;
                };
                if found.contains(&file) {
                    continue;
                }
                found.push(file);
                let importer = self.app_of_module(module.name(db).as_str());
                let mut imported = module_level_imports(db, file);
                imported.retain(|imported| {
                    let Some(app) = self.app_of_module(imported.name(db).as_str()) else {
                        return false;
                    };
                    !self.apps[app].external || importer == Some(app)
                });
                // the first import runs first
                pending.extend(imported.into_iter().rev());
            }
        }
        found
    }

    fn model(
        &self,
        model: &Model<'db>,
        models: &ModelIndex<'_, 'db>,
        registry: &Registry,
    ) -> DjangoModelStructure {
        let db = self.db;
        let structure = django_model_structure(db, model.definition);
        let key = ModelRef::of(db, model.definition).map(|model| model.key());
        let registration = key.as_ref().and_then(|key| registry.registered.get(key));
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
        DjangoModelStructure {
            symbol: definition_symbol(db, model.definition),
            abstract_model: structure
                .as_ref()
                .and_then(|structure| structure.abstract_model)
                .unwrap_or_default(),
            proxy: structure
                .as_ref()
                .and_then(|structure| structure.proxy)
                .unwrap_or_default(),
            fields,
            admins: registration
                .into_iter()
                .flatten()
                .map(AdminRef::symbol)
                .collect(),
            in_admin: registration.is_some(),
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
                models.lazy_target(db, model, &self.setting(setting)?)?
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
            related_name: relation.accessor.as_ref().map(ToString::to_string),
        })
    }

    /// the string a setting holds: the settings module's, or where it binds none, django's own
    /// default from `django.conf.global_settings`
    fn setting(&self, name: &str) -> Option<String> {
        let db = self.db;
        let settings = db.program_file(self.settings);
        let holder = if module_global_is_unbound(db, settings, name) {
            db.program_file(resolve_real(db, self.importing, GLOBAL_SETTINGS)?)
        } else {
            settings
        };
        let definition = module_global_definition(db, holder, name)?;
        ValueReader { db }
            .with_assigned(definition, |model, value| {
                string_literal_value(model, value)
            })
            .flatten()
    }

    /// what the admin registrations of the project's modules add up to, read in path order
    ///
    /// an installed app's own registrations, the ones `django.contrib.auth.admin` makes, are not
    /// read: reading one types the whole of the module it is in, admin classes, decorators and
    /// all, and django's own are slow enough to type to hold the answer up for minutes
    fn registry(&self) -> Registry {
        let db = self.db;
        let files: Vec<File> = self
            .project_files
            .modules
            .iter()
            .map(|(_, file)| *file)
            .collect();
        let mut registry = Registry {
            registered: FxHashMap::default(),
            complete: true,
        };
        for file in files {
            let facts = file_facts(db, file);
            registry.complete &= facts.registrations_complete;
            for registration in &facts.registrations {
                for model in &registration.models {
                    match registration.kind {
                        RegistrationKind::Register => {
                            // a second registration of a model is django's `AlreadyRegistered`,
                            // and the first stands
                            registry
                                .registered
                                .entry(model.key())
                                .or_insert_with(|| registration.admin.clone());
                        }
                        RegistrationKind::Unregister => {
                            registry.registered.remove(&model.key());
                        }
                    }
                }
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
                for class in &file_facts(db, file).classes {
                    match class.role {
                        ClassRole::Form => forms.push(class.symbol(file)),
                        ClassRole::Serializer => serializers.push(class.symbol(file)),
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
            for class in &file_facts(db, file).classes {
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
                    .registered
                    .iter()
                    .filter(|(_, admin)| admin.as_ref() == Some(&reference))
                    .filter_map(|(model, _)| self.full_label(&ModelRef::from_key(db, model)?))
                    .collect();
                models.sort();
                let registered = if inline {
                    None
                } else if !models.is_empty() {
                    Some(true)
                } else if registry.complete {
                    Some(false)
                } else {
                    None
                };
                admins.push(DjangoAdminStructure {
                    symbol: class.symbol(file),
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
        let mut views: Vec<(Definition<'db>, View)> = Vec::new();
        for route in django_routes(db, db.program_file(urlconf)) {
            let ResolvedDefinition::Definition(handler) = route.handler else {
                continue;
            };
            let kind = match handler.kind(db) {
                DefinitionKind::Class(_) => ViewKind::Class,
                DefinitionKind::Function(_) => ViewKind::Function,
                _ => continue,
            };
            if let Some((_, view)) = views.iter_mut().find(|(known, _)| *known == handler) {
                if !view.structure.routes.contains(&route.path) {
                    view.structure.routes.push(route.path);
                }
                continue;
            }
            let Some(module) = module_name_of(db, handler.file(db)) else {
                continue;
            };
            let templates = match kind {
                ViewKind::Class => class_templates(db, handler),
                ViewKind::Function => function_templates(db, handler),
            }
            .into_iter()
            .filter_map(|name| {
                let template = resolve_django_template(db, &name)?;
                Some(StructureSymbol {
                    name,
                    target: file_target(template),
                })
            })
            .collect();
            views.push((
                handler,
                View {
                    module,
                    structure: DjangoViewStructure {
                        symbol: definition_symbol(db, handler),
                        kind,
                        routes: vec![route.path],
                        templates,
                    },
                },
            ));
        }
        views.into_iter().map(|(_, view)| view).collect()
    }

    /// every signal receiver the project's modules connect, with the module the receiver is in
    fn receivers(&self) -> Vec<(String, DjangoReceiverStructure)> {
        let db = self.db;
        let mut found = Vec::new();
        for (_, file) in &self.project_files.modules {
            for receiver in &file_facts(db, *file).receivers {
                found.push((
                    receiver.module.to_string(),
                    DjangoReceiverStructure {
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
                    },
                ));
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

/// the templates a class-based view names in `template_name`
fn class_templates(db: &dyn Db, class: Definition<'_>) -> Vec<String> {
    match class_attribute_value(db, class, "template_name") {
        ClassAttributeValue::String(name) => vec![name],
        _ => Vec::new(),
    }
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

/// the modules the module-level import statements of `file` import, in the order they run
fn module_level_imports(db: &dyn Db, file: File) -> Vec<Module<'_>> {
    #[derive(Default)]
    struct Imports<'ast> {
        found: Vec<&'ast Stmt>,
    }

    impl<'ast> StatementVisitor<'ast> for Imports<'ast> {
        fn visit_stmt(&mut self, stmt: &'ast Stmt) {
            match stmt {
                Stmt::Import(_) | Stmt::ImportFrom(_) => self.found.push(stmt),
                // a function body runs when it is called and a class body imports nothing a
                // model module relies on
                Stmt::FunctionDef(_) | Stmt::ClassDef(_) => {}
                _ => walk_stmt(self, stmt),
            }
        }
    }

    let program_file = db.program_file(file);
    let parsed = parsed_module(db, program_file.python_file(db)).load(db);
    let importing = ImportingFile::File(file, program_file.resolver_environment(db));
    let mut imports = Imports::default();
    imports.visit_body(parsed.suite());
    let mut found = Vec::new();
    for statement in imports.found {
        match statement {
            Stmt::Import(import) => {
                for alias in &import.names {
                    // `import a.b` imports `a` and then `a.b`
                    let Some(name) = ModuleName::new(&alias.name) else {
                        continue;
                    };
                    for ancestor in name.ancestors().collect::<Vec<_>>().into_iter().rev() {
                        if let Some(module) = resolve_real_module(db, importing, &ancestor) {
                            found.push(module);
                        }
                    }
                }
            }
            Stmt::ImportFrom(import) => {
                // the module the statement names, resolved as python resolves it
                let Some(module) = resolve_module_for_import_from(db, importing, import)
                    .and_then(|module| resolve_real_module(db, importing, module.name(db)))
                else {
                    continue;
                };
                found.push(module);
                for alias in &import.names {
                    let Some(submodule) =
                        ModuleName::new(&format!("{}.{}", module.name(db), alias.name))
                    else {
                        continue;
                    };
                    if let Some(submodule) = resolve_real_module(db, importing, &submodule) {
                        found.push(submodule);
                    }
                }
            }
            _ => {}
        }
    }
    found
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

/// `module.Class` of the class `class` makes
fn qualified_name(db: &dyn Db, class: Definition<'_>) -> Option<String> {
    declaration(db, &ResolvedDefinition::Definition(class))?.qualified_name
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, get_size2::GetSize)]
enum ClassRole {
    Admin { inline: bool },
    Form,
    Serializer,
}

/// a class of a module django gives a role to
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
struct ClassFact {
    name: CompactString,
    name_range: TextRange,
    full_range: TextRange,
    role: ClassRole,
}

impl ClassFact {
    fn symbol(&self, file: File) -> StructureSymbol {
        StructureSymbol {
            name: self.name.to_string(),
            target: NavigationTarget {
                file,
                focus_range: self.name_range,
                full_range: self.full_range,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, get_size2::GetSize)]
enum RegistrationKind {
    Register,
    Unregister,
}

/// a call registering models with an admin site, or unregistering them
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
struct Registration {
    kind: RegistrationKind,
    models: Box<[ModelRef]>,
    /// the admin class registered, `None` for django's default
    admin: Option<AdminRef>,
}

/// a function connected to a signal
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
struct ReceiverFact {
    file: File,
    /// the module the function is in
    module: CompactString,
    name: CompactString,
    name_range: TextRange,
    full_range: TextRange,
    signal: CompactString,
    sender: Option<ModelRef>,
}

/// what one module says of the project's structure
#[derive(Debug, Clone, PartialEq, Eq, Default, get_size2::GetSize)]
struct FileFacts {
    classes: Box<[ClassFact]>,
    registrations: Box<[Registration]>,
    /// whether every registration with an admin site in the module was read in full
    registrations_complete: bool,
    receivers: Box<[ReceiverFact]>,
}

/// the admin classes, forms and serializers a module declares, the admin registrations it makes,
/// and the signal receivers it connects
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
fn file_facts(db: &dyn Db, file: File) -> FileFacts {
    let program_file = db.program_file(file);
    let parsed = parsed_module(db, program_file.python_file(db)).load(db);
    let model = SemanticModel::new(db, program_file);
    let source = source_text(db, file);
    let mut visitor = FactsVisitor {
        db,
        file,
        model: &model,
        // a registration or a connection spells the function it calls, at the call or at the
        // import that names it otherwise
        registers: source.contains("register"),
        connects: source.contains("receiver") || source.contains("connect"),
        classes: Vec::new(),
        registrations: Vec::new(),
        registrations_complete: true,
        receivers: Vec::new(),
        decorators: FxHashSet::default(),
    };
    visitor.visit_body(parsed.suite());
    FileFacts {
        classes: visitor.classes.into_boxed_slice(),
        registrations: visitor.registrations.into_boxed_slice(),
        registrations_complete: visitor.registrations_complete,
        receivers: visitor.receivers.into_boxed_slice(),
    }
}

struct FactsVisitor<'a, 'db> {
    db: &'db dyn Db,
    file: File,
    model: &'a SemanticModel<'db>,
    registers: bool,
    connects: bool,
    classes: Vec<ClassFact>,
    registrations: Vec<Registration>,
    registrations_complete: bool,
    receivers: Vec<ReceiverFact>,
    /// the calls already read as decorators
    decorators: FxHashSet<TextRange>,
}

impl FactsVisitor<'_, '_> {
    fn class(&mut self, class: &ast::StmtClassDef) {
        if class.bases().is_empty() {
            return;
        }
        let db = self.db;
        let names = mro_names(db, class.definition(self.model));
        let has = |base: &str| names.iter().any(|name| name == base);
        let role = if has(INLINE_MODEL_ADMIN) {
            Some(ClassRole::Admin { inline: true })
        } else if has(MODEL_ADMIN) {
            Some(ClassRole::Admin { inline: false })
        } else if has(BASE_FORM) {
            Some(ClassRole::Form)
        } else if has(BASE_SERIALIZER) {
            Some(ClassRole::Serializer)
        } else {
            None
        };
        if let Some(role) = role {
            self.classes.push(ClassFact {
                name: class.name.id.to_compact_string(),
                name_range: class.name.range(),
                full_range: class.range(),
                role,
            });
        }

        if self.registers {
            for decorator in &class.decorator_list {
                let Expr::Call(call) = &decorator.expression else {
                    continue;
                };
                if callee(db, self.model, call).as_deref() != Some(REGISTER_DECORATOR) {
                    continue;
                }
                self.decorators.insert(call.range());
                let admin = AdminRef {
                    file: self.file,
                    name: class.name.id.to_compact_string(),
                    name_range: class.name.range(),
                    full_range: class.range(),
                };
                match self.models(&call.arguments.args) {
                    Some(models) => self.registrations.push(Registration {
                        kind: RegistrationKind::Register,
                        models,
                        admin: Some(admin),
                    }),
                    None => self.registrations_complete = false,
                }
            }
        }
    }

    /// the models a registration's arguments name: each a model class, or a list or tuple of
    /// them. `None` where any can't be read
    fn models(&self, arguments: &[Expr]) -> Option<Box<[ModelRef]>> {
        let mut models = Vec::new();
        for argument in arguments {
            match argument {
                Expr::List(ast::ExprList { elts, .. })
                | Expr::Tuple(ast::ExprTuple { elts, .. }) => {
                    models.extend(self.models(elts)?);
                }
                Expr::Starred(_) => return None,
                single => models.push(self.model_named(single)?),
            }
        }
        Some(models.into_boxed_slice())
    }

    /// the model the class `expr` names
    fn model_named(&self, expr: &Expr) -> Option<ModelRef> {
        let ResolvedDefinition::Definition(definition) = single_definition(self.model, expr)?
        else {
            return None;
        };
        if !is_class_of(self.db, definition, MODEL) {
            return None;
        }
        ModelRef::of(self.db, definition)
    }

    /// the admin class `expr` names
    fn admin_named(&self, expr: &Expr) -> Option<AdminRef> {
        let ResolvedDefinition::Definition(definition) = single_definition(self.model, expr)?
        else {
            return None;
        };
        if !is_class_of(self.db, definition, MODEL_ADMIN) {
            return None;
        }
        let file = definition.file(self.db);
        let module = parsed_module(self.db, definition.python_file(self.db)).load(self.db);
        Some(AdminRef {
            file,
            name: declaration(self.db, &ResolvedDefinition::Definition(definition))?
                .name
                .into(),
            name_range: definition.focus_range(self.db, &module).range(),
            full_range: definition.full_range(self.db, &module).range(),
        })
    }

    /// `site.register(model_or_iterable, admin_class=None)` and `site.unregister(model_or_iterable)`
    fn site_call(&mut self, call: &ast::ExprCall) {
        if self.decorators.contains(&call.range()) {
            return;
        }
        let kind = match callee(self.db, self.model, call).as_deref() {
            Some(SITE_REGISTER) => RegistrationKind::Register,
            Some(SITE_UNREGISTER) => RegistrationKind::Unregister,
            Some(_) => return,
            None => {
                // a call the checker can't say what it calls may be a registration: without
                // django-stubs, `admin.site` is a `LazyObject` whose `register` it can't follow
                if GotoTarget::Expression(call.func.as_ref().into())
                    .expression_definitions(self.model, ImportAliasResolution::ResolveAliases)
                    .is_none_or(|definitions| definitions.is_empty())
                {
                    self.registrations_complete = false;
                }
                return;
            }
        };
        let Some(models) = call
            .arguments
            .find_argument_value("model_or_iterable", 0)
            .and_then(|models| self.models(std::slice::from_ref(models)))
        else {
            self.registrations_complete = false;
            return;
        };
        let admin = match kind {
            RegistrationKind::Unregister => None,
            RegistrationKind::Register => {
                match call.arguments.find_argument_value("admin_class", 1) {
                    None | Some(Expr::NoneLiteral(_)) => None,
                    Some(admin) => match self.admin_named(admin) {
                        Some(admin) => Some(admin),
                        None => {
                            self.registrations_complete = false;
                            return;
                        }
                    },
                }
            }
        };
        self.registrations.push(Registration {
            kind,
            models,
            admin,
        });
    }

    /// the signals a `receiver(...)` decorator or a `connect(...)` call names, each by its name:
    /// django's own by the name it is bound to, any other by its dotted path
    fn signals(&self, signal: &Expr) -> Vec<CompactString> {
        let signals = match signal {
            Expr::List(list) => &list.elts[..],
            Expr::Tuple(tuple) => &tuple.elts[..],
            single => std::slice::from_ref(single),
        };
        signals
            .iter()
            .filter_map(|signal| {
                let resolved = single_definition(self.model, signal)?;
                let qualified = declaration(self.db, &resolved)?.qualified_name?;
                Some(if qualified.starts_with("django.") {
                    qualified.rsplit('.').next()?.to_compact_string()
                } else {
                    qualified.to_compact_string()
                })
            })
            .collect()
    }

    fn receiver(&mut self, function: &ast::StmtFunctionDef) {
        for decorator in &function.decorator_list {
            let Expr::Call(call) = &decorator.expression else {
                continue;
            };
            if callee(self.db, self.model, call).as_deref() != Some(RECEIVER_DECORATOR) {
                continue;
            }
            self.decorators.insert(call.range());
            let Some(signal) = call.arguments.find_argument_value("signal", 0) else {
                continue;
            };
            let sender = call
                .arguments
                .find_keyword("sender")
                .and_then(|sender| self.model_named(&sender.value));
            let Some(module) = module_name_of(self.db, self.file) else {
                continue;
            };
            for signal in self.signals(signal) {
                self.receivers.push(ReceiverFact {
                    file: self.file,
                    module: module.to_compact_string(),
                    name: function.name.id.to_compact_string(),
                    name_range: function.name.range(),
                    full_range: function.range(),
                    signal,
                    sender: sender.clone(),
                });
            }
        }
    }

    /// `signal.connect(receiver, sender=None, ...)`
    fn connect(&mut self, call: &ast::ExprCall) {
        let ast::Expr::Attribute(attribute) = call.func.as_ref() else {
            return;
        };
        if !callee(self.db, self.model, call)
            .is_some_and(|callee| SIGNAL_CONNECTS.contains(&callee.as_str()))
        {
            return;
        }
        let Some(ResolvedDefinition::Definition(function)) = call
            .arguments
            .find_argument_value("receiver", 0)
            .and_then(|receiver| single_definition(self.model, receiver))
        else {
            return;
        };
        if !matches!(function.kind(self.db), DefinitionKind::Function(_)) {
            return;
        }
        let file = function.file(self.db);
        let Some(module) = module_name_of(self.db, file) else {
            return;
        };
        let parsed = parsed_module(self.db, function.python_file(self.db)).load(self.db);
        let sender = call
            .arguments
            .find_keyword("sender")
            .and_then(|sender| self.model_named(&sender.value));
        let name = declaration(self.db, &ResolvedDefinition::Definition(function))
            .map(|declaration| declaration.name)
            .unwrap_or_default();
        for signal in self.signals(&attribute.value) {
            self.receivers.push(ReceiverFact {
                file,
                module: module.to_compact_string(),
                name: name.to_compact_string(),
                name_range: function.focus_range(self.db, &parsed).range(),
                full_range: function.full_range(self.db, &parsed).range(),
                signal,
                sender: sender.clone(),
            });
        }
    }
}

impl<'ast> Visitor<'ast> for FactsVisitor<'_, '_> {
    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        match stmt {
            Stmt::ClassDef(class) => self.class(class),
            Stmt::FunctionDef(function) if self.connects => self.receiver(function),
            _ => {}
        }
        ruff_python_ast::visitor::walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &'ast Expr) {
        if let Expr::Call(call) = expr {
            if self.registers {
                self.site_call(call);
            }
            if self.connects {
                self.connect(call);
            }
        }
        walk_expr(self, expr);
    }
}

/// a database entry of `DATABASES`
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
struct DatabaseFact {
    alias: CompactString,
    engine: CompactString,
    name: Option<CompactString>,
    host: Option<CompactString>,
    port: Option<CompactString>,
    user: Option<CompactString>,
    file: File,
    alias_range: TextRange,
    entry_range: TextRange,
}

impl DatabaseFact {
    fn structure(&self, db: &dyn Db) -> DjangoDatabaseStructure {
        DjangoDatabaseStructure {
            alias: self.alias.to_string(),
            engine: self.engine.to_string(),
            name: self.name.as_ref().map(ToString::to_string),
            host: self.host.as_ref().map(ToString::to_string),
            port: self.port.as_ref().map(ToString::to_string),
            user: self.user.as_ref().map(ToString::to_string),
            symbol: Some(StructureSymbol {
                name: self.alias.to_string(),
                target: NavigationTarget::create(db, self.file, self.alias_range, self.entry_range),
            }),
        }
    }
}

/// what a settings module holds for the structure
#[derive(Debug, Clone, PartialEq, Eq, Default, get_size2::GetSize)]
struct SettingsFacts {
    /// `INSTALLED_APPS`, each entry that could be read, in order
    installed_apps: Box<[CompactString]>,
    root_urlconf: Option<CompactString>,
    databases: Box<[DatabaseFact]>,
}

/// what the settings module `settings` holds once it has run: each setting is the value the
/// checker says the module binds it to, followed through the imports that bring it in
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
fn settings_facts(db: &dyn Db, settings: File) -> SettingsFacts {
    let file = db.program_file(settings);
    let reader = ValueReader { db };
    let global = |name: &str| module_global_definition(db, file, name);
    SettingsFacts {
        installed_apps: global(INSTALLED_APPS)
            .and_then(|definition| {
                reader.with_assigned(definition, |model, value| reader.sequence(model, value, 0))
            })
            .unwrap_or_default()
            .into_boxed_slice(),
        root_urlconf: global(ROOT_URLCONF)
            .and_then(|definition| {
                reader.with_assigned(definition, |model, value| {
                    string_literal_value(model, value)
                })
            })
            .flatten()
            .map(CompactString::from),
        databases: global(DATABASES)
            .and_then(|definition| {
                reader.with_assigned(definition, |model, value| reader.databases(model, value))
            })
            .unwrap_or_default()
            .into_boxed_slice(),
    }
}

/// reads the values a settings module's assignments hold, through the checker
struct ValueReader<'db> {
    db: &'db dyn Db,
}

impl<'db> ValueReader<'db> {
    /// `read` of the value the assignment `definition` makes, where it binds one name to all of
    /// it
    fn with_assigned<R>(
        &self,
        definition: Definition<'db>,
        read: impl FnOnce(&SemanticModel<'db>, &Expr) -> R,
    ) -> Option<R> {
        let db = self.db;
        let file = definition.program_file(db);
        let module = parsed_module(db, file.python_file(db)).load(db);
        let value = match definition.kind(db) {
            // an unpacking target holds part of the value
            DefinitionKind::Assignment(assignment)
                if matches!(assignment.target(&module), Expr::Name(_)) =>
            {
                assignment.value(&module)
            }
            DefinitionKind::AnnotatedAssignment(assignment) => assignment.value(&module)?,
            _ => return None,
        };
        Some(read(&SemanticModel::new(db, file), value))
    }

    /// the strings a sequence of them holds: a list or tuple display, a concatenation of
    /// sequences, or a name bound to one. what can't be read is left out
    fn sequence(
        &self,
        model: &SemanticModel<'db>,
        expr: &Expr,
        depth: usize,
    ) -> Vec<CompactString> {
        const MAX_DEPTH: usize = 8;
        if depth > MAX_DEPTH {
            return Vec::new();
        }
        match expr {
            Expr::List(ast::ExprList { elts, .. }) | Expr::Tuple(ast::ExprTuple { elts, .. }) => {
                elts.iter()
                    .flat_map(|element| match element {
                        Expr::Starred(starred) => self.sequence(model, &starred.value, depth + 1),
                        element => string_literal_value(model, element)
                            .map(CompactString::from)
                            .into_iter()
                            .collect(),
                    })
                    .collect()
            }
            Expr::BinOp(binary) if binary.op == ast::Operator::Add => {
                let mut found = self.sequence(model, &binary.left, depth + 1);
                found.extend(self.sequence(model, &binary.right, depth + 1));
                found
            }
            Expr::Name(_) => match single_definition(model, expr) {
                Some(ResolvedDefinition::Definition(definition)) => self
                    .with_assigned(definition, |model, value| {
                        self.sequence(model, value, depth + 1)
                    })
                    .unwrap_or_default(),
                _ => Vec::new(),
            },
            _ => Vec::new(),
        }
    }

    /// each entry of a `DATABASES` dict display whose engine can be read
    fn databases(&self, model: &SemanticModel<'db>, expr: &Expr) -> Vec<DatabaseFact> {
        let Expr::Dict(dict) = expr else {
            return Vec::new();
        };
        {
            dict.items
                .iter()
                .filter_map(|item| {
                    let key = item.key.as_ref()?;
                    let alias = string_literal_value(model, key)?;
                    let Expr::Dict(entry) = &item.value else {
                        return None;
                    };
                    let setting = |name: &str| {
                        entry.items.iter().find(|item| {
                            item.key
                                .as_ref()
                                .and_then(|key| string_literal_value(model, key))
                                .as_deref()
                                == Some(name)
                        })
                    };
                    // django takes an empty string for a setting left at its default
                    let text = |name: &str| {
                        setting(name)
                            .and_then(|item| string_literal_value(model, &item.value))
                            .filter(|value| !value.is_empty())
                            .map(CompactString::from)
                    };
                    let engine = text("ENGINE")?;
                    let name = if engine == SQLITE_ENGINE {
                        // a file, given where django finds it, or a database django's sqlite
                        // backend keeps in memory, which `is_in_memory_db` tells by its name
                        setting("NAME").and_then(|item| {
                            if let Some(name) = string_literal_value(model, &item.value)
                                && (name == SQLITE_IN_MEMORY || name.contains(SQLITE_MEMORY_MODE))
                            {
                                return Some(name.into());
                            }
                            self.path(model, &item.value, 0)
                                .filter(|path| path.is_absolute())
                                .map(|path| path.as_str().to_compact_string())
                        })
                    } else {
                        text("NAME")
                    };
                    Some(DatabaseFact {
                        alias: alias.into(),
                        engine,
                        name,
                        host: text("HOST"),
                        port: text("PORT"),
                        user: text("USER"),
                        file: model.file(),
                        alias_range: key.range(),
                        entry_range: TextRange::new(key.start(), item.value.end()),
                    })
                })
                .collect()
        }
    }

    /// the path a settings expression builds, from `__file__` through `pathlib` and `os.path`:
    /// each operation is the one the checker resolves it to, never one spelled alike
    fn path(&self, model: &SemanticModel<'db>, expr: &Expr, depth: usize) -> Option<SystemPathBuf> {
        const MAX_DEPTH: usize = 16;
        if depth > MAX_DEPTH {
            return None;
        }
        let db = self.db;
        if let Some(text) = string_literal_value(model, expr) {
            return Some(SystemPathBuf::from(text));
        }
        match expr {
            Expr::Name(name) if name.id.as_str() == "__file__" => {
                let file = model.program_file();
                (module_global_definition(db, file, "__file__").is_none()
                    && reads_module_implicit_global(model, name))
                .then(|| {
                    file.file(db)
                        .path(db)
                        .as_system_path()
                        .map(SystemPath::to_path_buf)
                })
                .flatten()
            }
            Expr::Name(_) => {
                let ResolvedDefinition::Definition(definition) = single_definition(model, expr)?
                else {
                    return None;
                };
                self.with_assigned(definition, |model, value| {
                    self.path(model, value, depth + 1)
                })
                .flatten()
            }
            Expr::BinOp(binary) if binary.op == ast::Operator::Div => {
                let (definitions, _) = definitions_for_bin_op(model, binary)?;
                if !all_named(db, &definitions, PATH_DIVIDE) {
                    return None;
                }
                let mut path = self.path(model, &binary.left, depth + 1)?;
                path.push(string_literal_value(model, &binary.right)?);
                Some(path)
            }
            Expr::Attribute(attribute) if attribute.attr.as_str() == "parent" => {
                if !all_named(
                    db,
                    &definitions_for_attribute(model, attribute),
                    PATH_PARENT,
                ) {
                    return None;
                }
                Some(
                    self.path(model, &attribute.value, depth + 1)?
                        .parent()?
                        .to_path_buf(),
                )
            }
            Expr::Call(call) => {
                let callee = callee(db, model, call)?;
                let argument = |index: usize| call.arguments.args.get(index);
                if callee == PATH_CLASS && call.arguments.args.len() == 1 {
                    return self.path(model, argument(0)?, depth + 1);
                }
                if (callee == PATH_RESOLVE || callee == PATH_ABSOLUTE) && call.arguments.is_empty()
                {
                    let Expr::Attribute(method) = call.func.as_ref() else {
                        return None;
                    };
                    let path = self.path(model, &method.value, depth + 1)?;
                    return if callee == PATH_RESOLVE {
                        db.system().canonicalize_path(&path).ok()
                    } else {
                        path.is_absolute().then_some(path)
                    };
                }
                let (module, function) = callee.rsplit_once('.')?;
                if !OS_PATH_MODULES.contains(&module) {
                    return None;
                }
                match function {
                    "join" => {
                        let mut arguments = call.arguments.args.iter();
                        let mut path = self.path(model, arguments.next()?, depth + 1)?;
                        for argument in arguments {
                            path.push(string_literal_value(model, argument)?);
                        }
                        Some(path)
                    }
                    "dirname" => Some(
                        self.path(model, argument(0)?, depth + 1)?
                            .parent()?
                            .to_path_buf(),
                    ),
                    "realpath" => db
                        .system()
                        .canonicalize_path(&self.path(model, argument(0)?, depth + 1)?)
                        .ok(),
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

/// whether every definition is the declaration `qualified`
fn all_named(db: &dyn Db, definitions: &[ResolvedDefinition<'_>], qualified: &str) -> bool {
    !definitions.is_empty()
        && definitions.iter().all(|definition| {
            declaration(db, definition)
                .and_then(|declaration| declaration.qualified_name)
                .as_deref()
                == Some(qualified)
        })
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
                def __init__(self, to, on_delete, to_field=None, **kwargs): ...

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
                    if model.abstract_model {
                        line.push_str(" abstract");
                    }
                    if model.proxy {
                        line.push_str(" proxy");
                    }
                    if model.in_admin {
                        line.push_str(" in admin");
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
                        view.templates
                            .iter()
                            .map(|template| named(test, template))
                            .collect::<Vec<_>>()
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
                "  model Group @ django/contrib/auth/models.py:5",
                "    field name @ django/contrib/auth/models.py:6 CharField",
                "  model User @ django/contrib/auth/models.py:8",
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
                "  view IndexView @ polls/views.py:5 class [\"/polls/\"] templates [\"polls/index.html @ polls/templates/polls/index.html:1\"]",
                "  view vote @ polls/views.py:8 function [\"/polls/<int:question_id>/vote/\", \"/polls/v/<int:question_id>/\"] templates [\"polls/detail.html @ polls/templates/polls/detail.html:1\"]",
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
        assert_function_query_was_run(&test.db, super::file_facts, views, &events);
        assert_function_query_was_not_run(&test.db, super::file_facts, models, &events);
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
        let unregistered = shop("", models, admin);
        assert_eq!(
            lines(&unregistered, "  admin"),
            ["  admin OrderAdmin @ shop/admin.py:6 [] not registered"]
        );

        // `elsewhere` can't be resolved, so what its `register` does can't be told
        let unknown = shop(
            "",
            models,
            &format!(
                "{admin}
            from elsewhere import site

            site.register(Order, OrderAdmin)
            "
            ),
        );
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
}
