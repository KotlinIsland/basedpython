//! the dotted paths a settings module names code by, which django imports
//!
//! ```py
//! MIDDLEWARE = ["django.middleware.security.SecurityMiddleware", "proj.middleware.Timing"]
//! WSGI_APPLICATION = "proj.wsgi.application"
//! ```
//!
//! django imports each middleware with `import_string` as it builds its request handler, and
//! `runserver` the application. which settings hold paths, where in their value, and how django
//! imports them is django's code, spread over the functions that read each setting, so it is
//! written down here as `SETTINGS` rather than read out of django: a setting is read only where
//! the installed django gives it a default, so a setting a release of django doesn't have is not
//! taken for one. a path is read only where the settings module holds it once it has run
//! ([`module_settings`]), written in one of the project's modules ([`Origin`])

use compact_str::CompactString;
use ruff_db::files::File;
use ruff_db::parsed::parsed_module;
use ruff_python_ast::name::Name;
use ruff_python_ast::{self as ast, Stmt};
use ty_module_resolver::{ImportingFile, Module, ModuleName, resolve_module, resolve_real_module};
use ty_python_core::symbol::Symbol;
use ty_python_core::{ProgramFile, global_scope, place_table};

use crate::Db;
use crate::django_registry::settings::{
    Entry, ModuleSettings, Origin, SettingRead, Value, binds_globals_by_any_name, module_settings,
};
use crate::django_registry::{GLOBAL_SETTINGS, qualified_name, resolve_real};
use crate::types::ide_support::module_global_definition;

/// how django imports a path
#[derive(Debug, Clone, Copy, PartialEq, Eq, get_size2::GetSize)]
pub enum Import {
    /// `import_string`: the path up to its last dot is a module, and what follows an attribute of it
    Attribute,
    /// `import_module`: the path is a module
    Module,
    /// `AppConfig.create`, of an `INSTALLED_APPS` entry: the path is a module, or else as
    /// [`Import::Attribute`] the config class
    App,
}

/// where in a setting's value the paths are
#[derive(Debug, Clone, Copy)]
enum Shape {
    /// the setting is a path
    Path,
    /// a list or tuple of paths
    Paths,
    /// a list or tuple of dicts, each holding a path under the key
    EachKey(&'static str),
    /// a dict of dicts, each holding a path under the key
    EachValueKey(&'static str),
    /// `TEMPLATES`, a list of engines, each a dict naming its backend under `BACKEND`, whose
    /// `OPTIONS` hold more paths where the backend is one of django's own
    Templates,
}

/// a setting django imports paths of, with how and when
struct Rule {
    setting: &'static str,
    shape: Shape,
    import: Import,
    /// when django imports it, raising where the path names nothing
    fails: &'static str,
}

/// the settings whose paths django imports, each with the function of django's that does
const SETTINGS: &[Rule] = &[
    // `django.apps.registry.Apps.populate`, through `AppConfig.create`
    Rule {
        setting: "INSTALLED_APPS",
        shape: Shape::Paths,
        import: Import::App,
        fails: "django raises `ImportError` as it sets up the installed apps",
    },
    // `django.core.handlers.base.BaseHandler.load_middleware`
    Rule {
        setting: "MIDDLEWARE",
        shape: Shape::Paths,
        import: Import::Attribute,
        fails: "django raises `ImportError` as it builds its request handler, before it serves a request",
    },
    // `django.contrib.auth._get_backends`
    Rule {
        setting: "AUTHENTICATION_BACKENDS",
        shape: Shape::Paths,
        import: Import::Attribute,
        fails: "django raises `ImportError` as it authenticates a user",
    },
    // `django.core.servers.basehttp.get_internal_wsgi_application`
    Rule {
        setting: "WSGI_APPLICATION",
        shape: Shape::Path,
        import: Import::Attribute,
        fails: "`runserver` raises `ImproperlyConfigured` as it loads the application",
    },
    // `django.db.models.options.Options._get_default_pk_class`
    Rule {
        setting: "DEFAULT_AUTO_FIELD",
        shape: Shape::Path,
        import: Import::Attribute,
        fails: "django raises `ImproperlyConfigured` as it makes a model that takes its primary key from the setting",
    },
    // `django.template.utils.EngineHandler`, and the engines of `django.template.backends`
    Rule {
        setting: "TEMPLATES",
        shape: Shape::Templates,
        import: Import::Attribute,
        fails: "django raises `ImportError` as it loads the template engines, which `manage.py check` does",
    },
    // `django.contrib.auth.hashers.get_hashers`
    Rule {
        setting: "PASSWORD_HASHERS",
        shape: Shape::Paths,
        import: Import::Attribute,
        fails: "django raises `ImportError` as it hashes or checks a password",
    },
    // `django.contrib.auth.password_validation.get_password_validators`
    Rule {
        setting: "AUTH_PASSWORD_VALIDATORS",
        shape: Shape::EachKey("NAME"),
        import: Import::Attribute,
        fails: "django raises `ImproperlyConfigured` as it validates a password",
    },
    // `django.utils.log.configure_logging`
    Rule {
        setting: "LOGGING_CONFIG",
        shape: Shape::Path,
        import: Import::Attribute,
        fails: "django raises `ImportError` as it configures logging, as it is set up",
    },
    // `django.urls.resolvers.URLResolver.urlconf_module`
    Rule {
        setting: "ROOT_URLCONF",
        shape: Shape::Path,
        import: Import::Module,
        fails: "django raises `ModuleNotFoundError` as it resolves a url, which `manage.py check` does",
    },
    // `django.contrib.sessions.middleware.SessionMiddleware`
    Rule {
        setting: "SESSION_ENGINE",
        shape: Shape::Path,
        import: Import::Module,
        fails: "django raises `ModuleNotFoundError` as it builds a session",
    },
    // `django.contrib.sessions.backends.base.SessionBase`
    Rule {
        setting: "SESSION_SERIALIZER",
        shape: Shape::Path,
        import: Import::Attribute,
        fails: "django raises `ImportError` as it builds a session",
    },
    // `django.contrib.messages.storage.default_storage`
    Rule {
        setting: "MESSAGE_STORAGE",
        shape: Shape::Path,
        import: Import::Attribute,
        fails: "django raises `ImportError` as it stores a request's messages",
    },
    // `django.core.mail.get_connection`
    Rule {
        setting: "EMAIL_BACKEND",
        shape: Shape::Path,
        import: Import::Attribute,
        fails: "django raises `ImportError` as it sends mail",
    },
    // `django.core.checks.security.csrf.check_csrf_failure_view`, through `get_callable`
    Rule {
        setting: "CSRF_FAILURE_VIEW",
        shape: Shape::Path,
        import: Import::Attribute,
        fails: "django's system checks fail importing it, which stops `manage.py check`",
    },
    // `django.forms.renderers.get_default_renderer`
    Rule {
        setting: "FORM_RENDERER",
        shape: Shape::Path,
        import: Import::Attribute,
        fails: "django raises `ImportError` as it renders a form",
    },
    // `django.core.signing.get_cookie_signer`
    Rule {
        setting: "SIGNING_BACKEND",
        shape: Shape::Path,
        import: Import::Attribute,
        fails: "django raises `ImportError` as it signs a cookie",
    },
    // `django.test.utils.get_runner`
    Rule {
        setting: "TEST_RUNNER",
        shape: Shape::Path,
        import: Import::Attribute,
        fails: "`manage.py test` raises `AttributeError` or `ImportError` as it loads the runner",
    },
    // `django.utils.log.AdminEmailHandler`, which django's default `LOGGING` makes as it is set up
    Rule {
        setting: "DEFAULT_EXCEPTION_REPORTER",
        shape: Shape::Path,
        import: Import::Attribute,
        fails: "django raises `ImportError` as it reports an error",
    },
    // `django.views.debug.get_default_exception_reporter_filter`
    Rule {
        setting: "DEFAULT_EXCEPTION_REPORTER_FILTER",
        shape: Shape::Path,
        import: Import::Attribute,
        fails: "django raises `ImportError` as it reports an error",
    },
    // `django.contrib.staticfiles.finders.get_finders`
    Rule {
        setting: "STATICFILES_FINDERS",
        shape: Shape::Paths,
        import: Import::Attribute,
        fails: "django raises `ImportError` as it finds static files, which `manage.py check` does",
    },
    // `django.core.files.uploadhandler.load_handler`
    Rule {
        setting: "FILE_UPLOAD_HANDLERS",
        shape: Shape::Paths,
        import: Import::Attribute,
        fails: "django raises `ImportError` as it reads an upload",
    },
    // `django.core.cache.CacheHandler.create_connection`
    Rule {
        setting: "CACHES",
        shape: Shape::EachValueKey("BACKEND"),
        import: Import::Attribute,
        fails: "django raises `InvalidCacheBackendError` as it opens the cache, which `manage.py check` does",
    },
    // `django.core.files.storage.handler.StorageHandler.create_storage`
    Rule {
        setting: "STORAGES",
        shape: Shape::EachValueKey("BACKEND"),
        import: Import::Attribute,
        fails: "django raises `InvalidStorageError` as it opens the storage",
    },
    // `django.tasks.TaskBackendHandler.create_connection`
    Rule {
        setting: "TASKS",
        shape: Shape::EachValueKey("BACKEND"),
        import: Import::Attribute,
        fails: "django raises `InvalidTaskBackend` as it opens the task backend",
    },
];

/// the settings of [`SETTINGS`] django reads without giving a default, which a project must give:
/// `get_resolver` reads `settings.ROOT_URLCONF`
const WITHOUT_DEFAULT: &[&str] = &["ROOT_URLCONF"];

/// the template backends of django's own whose `OPTIONS` name code by path, with each option,
/// read off their `__init__` and the `Engine` the first makes
const DJANGO_TEMPLATES: &str = "django.template.backends.django.DjangoTemplates";
const JINJA2: &str = "django.template.backends.jinja2.Jinja2";

/// a path a setting of the settings module holds, which django imports
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub struct SettingPath {
    pub(crate) setting: &'static str,
    pub(crate) import: Import,
    pub(crate) path: CompactString,
    /// the expression of one of the project's modules that makes the path
    pub(crate) origin: Origin,
    /// when django imports it
    pub(crate) fails: &'static str,
}

/// every path the settings module `settings` holds that django imports
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
pub fn setting_paths(db: &dyn Db, settings: File) -> Box<[SettingPath]> {
    let importing =
        ImportingFile::File(settings, db.program_file(settings).resolver_environment(db));
    let Some(defaults) =
        resolve_real(db, importing, GLOBAL_SETTINGS).map(|defaults| module_settings(db, defaults))
    else {
        return Box::default();
    };
    let own: &ModuleSettings = module_settings(db, settings);
    let mut paths = Vec::new();
    for rule in SETTINGS {
        // a setting the installed django gives no default is not one it reads
        if !WITHOUT_DEFAULT.contains(&rule.setting)
            && !matches!(defaults.read(rule.setting), SettingRead::Bound(_))
        {
            continue;
        }
        let SettingRead::Bound(value) = own.read(rule.setting) else {
            continue;
        };
        let mut add = |value: &Value, import: Import| {
            if let Value::Str(path, Some(origin)) = value {
                paths.push(SettingPath {
                    setting: rule.setting,
                    import,
                    path: path.clone(),
                    origin: *origin,
                    fails: rule.fails,
                });
            }
        };
        match rule.shape {
            Shape::Path => add(value, rule.import),
            Shape::Paths => items(value).for_each(|item| add(item, rule.import)),
            Shape::EachKey(key) => {
                for item in items(value) {
                    if let Some(path) = entry(item, key) {
                        add(path, rule.import);
                    }
                }
            }
            Shape::EachValueKey(key) => {
                if let Value::Dict(entries) = value {
                    for each in entries {
                        if let Some(path) = entry(&each.value, key) {
                            add(path, rule.import);
                        }
                    }
                }
            }
            Shape::Templates => {
                for engine in items(value) {
                    let Some(backend) = entry(engine, "BACKEND") else {
                        continue;
                    };
                    add(backend, Import::Attribute);
                    let Value::Str(backend, _) = backend else {
                        continue;
                    };
                    let Some(options) = entry(engine, "OPTIONS") else {
                        continue;
                    };
                    match backend_class(db, importing, backend).as_deref() {
                        Some(DJANGO_TEMPLATES) => {
                            // `Engine.__init__`'s `context_processors`, `loaders`, `libraries`
                            // and `builtins`
                            if let Some(processors) = entry(options, "context_processors") {
                                items(processors).for_each(|item| add(item, Import::Attribute));
                            }
                            if let Some(loaders) = entry(options, "loaders") {
                                for loader in items(loaders) {
                                    // `("cached.Loader", [...])` names the loader first, and its
                                    // arguments after it are the loader's to read
                                    match loader {
                                        Value::Seq(parts) | Value::Prefix(parts) => {
                                            if let Some(first) = parts.first() {
                                                add(first, Import::Attribute);
                                            }
                                        }
                                        loader => add(loader, Import::Attribute),
                                    }
                                }
                            }
                            if let Some(Value::Dict(libraries)) = entry(options, "libraries") {
                                for library in libraries {
                                    add(&library.value, Import::Module);
                                }
                            }
                            if let Some(builtins) = entry(options, "builtins") {
                                items(builtins).for_each(|item| add(item, Import::Module));
                            }
                        }
                        Some(JINJA2) => {
                            if let Some(processors) = entry(options, "context_processors") {
                                items(processors).for_each(|item| add(item, Import::Attribute));
                            }
                            if let Some(environment) = entry(options, "environment") {
                                add(environment, Import::Attribute);
                            }
                        }
                        // a backend of another's reads its options as it chooses
                        _ => {}
                    }
                }
            }
        }
    }
    paths.into_boxed_slice()
}

/// the items of a list or tuple that python certainly holds
fn items(value: &Value) -> impl Iterator<Item = &Value> {
    match value {
        Value::Seq(items) | Value::Prefix(items) => &items[..],
        _ => &[],
    }
    .iter()
}

/// the value a dict holds under `key`
fn entry<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    let Value::Dict(entries) = value else {
        return None;
    };
    entries
        .iter()
        .find(|Entry { key: written, .. }| written == key)
        .map(|entry| &entry.value)
}

/// the qualified name of the class a template engine's `BACKEND` names
fn backend_class(db: &dyn Db, importing: ImportingFile<'_>, backend: &str) -> Option<String> {
    let Resolution::Member { file, name, .. } = resolve(db, importing, backend, Import::Attribute)
    else {
        return None;
    };
    qualified_name(
        db,
        module_global_definition(db, db.program_file(file), &name)?,
    )
}

/// what django imports for a path
#[derive(Debug)]
pub enum Resolution<'db> {
    /// a module
    Module(Module<'db>),
    /// the attribute `name` of `module`, whose code python runs is in `file`
    Member {
        module: Module<'db>,
        file: File,
        name: Name,
    },
    /// nothing: django's import fails
    Nothing(Missing),
    /// what it is can't be told
    Unknown,
}

/// why a path names nothing python can import
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Missing {
    /// no module of this name can be found
    Module(ModuleName),
    /// the module binds no such name
    Member { module: ModuleName, name: Name },
    /// a path `import_string` needs a module and a name of, which has no dot to split it at
    NoModule,
}

impl std::fmt::Display for Missing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Missing::Module(module) => write!(f, "there is no module `{module}`"),
            Missing::Member { module, name } => {
                write!(f, "module `{module}` has no member `{name}`")
            }
            Missing::NoModule => f.write_str("there is no module to import it from"),
        }
    }
}

/// what django imports for `path`, imported as `import` from a module of `importing`'s
/// environment
pub(crate) fn resolve<'db>(
    db: &'db dyn Db,
    importing: ImportingFile<'db>,
    path: &str,
    import: Import,
) -> Resolution<'db> {
    // an app's entry that names no module is a config class, unless it can't be one
    let mut no_app = None;
    if matches!(import, Import::Module | Import::App) {
        match module(db, importing, path) {
            Ok(module) => return Resolution::Module(module),
            Err(Resolution::Nothing(missing)) if import == Import::App => no_app = Some(missing),
            Err(resolution) => return resolution,
        }
    }
    let Some((module_path, name)) = path.rsplit_once('.') else {
        return Resolution::Nothing(no_app.unwrap_or(Missing::NoModule));
    };
    let module = match module(db, importing, module_path) {
        Ok(module) => module,
        Err(resolution) => return resolution,
    };
    let Some(name) = ModuleName::new(name).map(|_| Name::new(name)) else {
        return Resolution::Unknown;
    };
    // the code python runs, rather than a stub of it
    let Some(file) =
        resolve_real_module(db, importing, module.name(db)).and_then(|real| real.file(db))
    else {
        return Resolution::Unknown;
    };
    if binds(db, file, &name) {
        return Resolution::Member { module, file, name };
    }
    // `getattr` finds a submodule only where something imported it first
    if let Some(submodule) = ModuleName::new(path)
        && let Some(submodule) = resolve_module(db, importing, &submodule)
    {
        return Resolution::Module(submodule);
    }
    if may_bind_unlisted(db, file) {
        return Resolution::Unknown;
    }
    Resolution::Nothing(Missing::Member {
        module: module.name(db).clone(),
        name,
    })
}

/// the module `path`, or what resolving it gives where there is none
fn module<'db>(
    db: &'db dyn Db,
    importing: ImportingFile<'db>,
    path: &str,
) -> Result<Module<'db>, Resolution<'db>> {
    let Some(name) = ModuleName::new(path) else {
        return Err(Resolution::Unknown);
    };
    if let Some(module) = resolve_module(db, importing, &name) {
        return Ok(module);
    }
    // a module the project's configuration allows to be unresolved, as `unresolved-import` does
    let analysis = db.analysis_settings(importing.file(db));
    if analysis
        .allowed_unresolved_imports
        .matches(&name)
        .is_include()
        || analysis
            .replace_imports_with_any
            .matches(&name)
            .is_include()
    {
        return Err(Resolution::Unknown);
    }
    // python's error names the first package on the way that can't be found
    let missing = name
        .ancestors()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .find(|ancestor| resolve_module(db, importing, ancestor).is_none())
        .unwrap_or(name);
    Err(Resolution::Nothing(Missing::Module(missing)))
}

/// whether a statement of `file` binds the global `name`
fn binds(db: &dyn Db, file: File, name: &str) -> bool {
    place_table(db, global_scope(db, db.program_file(file)))
        .symbol_by_name(name)
        .is_some_and(Symbol::is_bound)
}

/// whether `file` may bind a global its statements don't name: by a module `__getattr__`, by a
/// star import of a module that can't be read, or by writing its globals by any name
fn may_bind_unlisted(db: &dyn Db, file: File) -> bool {
    if binds(db, file, "__getattr__") || binds_globals_by_any_name(db, file) {
        return true;
    }
    let program_file: ProgramFile<'_> = db.program_file(file);
    let importing = ImportingFile::File(file, program_file.resolver_environment(db));
    let parsed = parsed_module(db, program_file.python_file(db)).load(db);
    let mut star_imports = Vec::new();
    let mut collect = StarImports(&mut star_imports);
    ruff_python_ast::statement_visitor::StatementVisitor::visit_body(&mut collect, parsed.suite());
    star_imports.into_iter().any(|import| {
        ty_module_resolver::resolve_module_for_import_from(db, importing, import)
            .and_then(|module| module.file(db))
            .is_none()
    })
}

/// the star imports of a module, wherever they are written
struct StarImports<'a, 'ast>(&'a mut Vec<&'ast ast::StmtImportFrom>);

impl<'ast> ruff_python_ast::statement_visitor::StatementVisitor<'ast> for StarImports<'_, 'ast> {
    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        if let Stmt::ImportFrom(import) = stmt
            && import.names.iter().any(|alias| alias.name.as_str() == "*")
        {
            self.0.push(import);
        }
        ruff_python_ast::statement_visitor::walk_stmt(self, stmt);
    }
}
