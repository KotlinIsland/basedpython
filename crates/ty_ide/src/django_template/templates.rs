//! every directory django loads a template from
//!
//! django finds a template by trying each directory its engines were configured
//! with, in turn: the `DIRS` of each engine, and with `APP_DIRS` on, the
//! `templates` directory of every installed app. a template is missing when none
//! of them holds it, so saying one is missing takes every one of those
//! directories: a setting that couldn't be read, an engine that isn't django's
//! own, loaders named by hand, an app that can't be found each leave a directory
//! nothing here can name, and then nothing is said about any template at all

use compact_str::{CompactString, ToCompactString};
use ruff_db::files::{File, system_path_to_file};
use ruff_db::parsed::parsed_module;
use ruff_db::system::SystemPathBuf;
use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{self as ast, Expr, ExprContext, Stmt};
use ruff_text_size::{Ranged, TextRange};
use ty_module_resolver::{ImportingFile, ModuleName, file_to_module, resolve_real_module};
use ty_project::{Db, Project};
use ty_python_semantic::SemanticModel;
use ty_python_semantic::types::ide_support::{ClassLineage, TypeHierarchyClass, class_lineage};

use super::settings::{
    INSTALLED_APPS_SETTING, Settings, TEMPLATES_SETTING, Value, overrides, settings_files,
};

/// the directory of an app the app-directories loader looks in
const TEMPLATE_DIRECTORY: &str = "templates";

/// django's own template backend, the one whose loading is read here
const DJANGO_BACKEND: &str = "django.template.backends.django.DjangoTemplates";

/// the module of an app django looks for its configuration in
const APPS_MODULE: &str = "apps";

/// the class every app configuration descends from
const APP_CONFIG: (&str, &str) = ("django.apps.config", "AppConfig");

/// every directory one of the project's template engines loads from, or `None`
/// where they can't all be named
///
/// which settings module django runs under is the environment's to say, so the
/// directories are those of every module that could be it: the ones a script
/// names, and every other module of the project that writes engines of its own
pub(super) fn template_directories(db: &dyn Db, project: Project) -> Option<&[SystemPathBuf]> {
    searched(db, project).map(|searched| &*searched.directories)
}

/// those of [`template_directories`] that are an installed app's, which are where the app is and not
/// where the settings say
pub(super) fn app_template_directories(db: &dyn Db, project: Project) -> Option<&[SystemPathBuf]> {
    searched(db, project).map(|searched| &*searched.of_apps)
}

/// every directory django compiles a template from as one of its own, or `None`
/// where they can't all be named
///
/// the directories are those django loads from. what is added is that a
/// template in one of them is compiled with the tag libraries django finds by
/// itself: an engine that gives a library a name of its own
/// (`OPTIONS["libraries"]`) loads something else under a name read here
pub(super) fn compiled_directories(db: &dyn Db, project: Project) -> Option<&[SystemPathBuf]> {
    searched(db, project)
        .filter(|searched| !searched.names_libraries)
        .map(|searched| &*searched.directories)
}

/// what the template engines of every settings module of the project search
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
struct Searched {
    directories: Box<[SystemPathBuf]>,
    /// those that are an installed app's
    of_apps: Box<[SystemPathBuf]>,
    /// whether one of the engines names tag libraries itself
    names_libraries: bool,
}

#[salsa::tracked(returns(as_ref), heap_size=ruff_memory_usage::heap_size)]
fn searched(db: &dyn Db, project: Project) -> Option<Searched> {
    let named = settings_files(db, project)?;
    let mut directories = Vec::new();
    let mut of_apps = Vec::new();
    let mut names_libraries = false;

    for settings in &named {
        // a settings module that binds no engines has them from somewhere this
        // did not read
        let Engines::Searching {
            directories: found,
            of_apps: found_of_apps,
            names_libraries: names,
        } = engines_of(db, *settings)?
        else {
            return None;
        };
        directories.extend(found);
        of_apps.extend(found_of_apps);
        names_libraries |= names;
    }

    // every file of the project is read for what it overrides, under this one query
    // that every check of a template name waits on. so it is asked for last, where
    // the settings' own engines have not already left every name unknown
    let overrides = overrides(db, project);
    if overrides.templates {
        return None;
    }
    for settings in &overrides.settings_modules {
        if !named.contains(settings)
            && let Engines::Searching {
                directories: found,
                of_apps: found_of_apps,
                names_libraries: names,
            } = engines_of(db, *settings)?
        {
            directories.extend(found);
            of_apps.extend(found_of_apps);
            names_libraries |= names;
        }
    }

    directories.extend_from_slice(&of_apps);
    directories.sort_unstable();
    directories.dedup();
    Some(Searched {
        directories: directories.into_boxed_slice(),
        of_apps: of_apps.into_boxed_slice(),
        names_libraries,
    })
}

/// the template engines of a settings module
enum Engines {
    /// the module binds none, which makes it no settings module of its own
    Unbound,
    /// every directory its engines load from, those of the installed apps by
    /// themselves, and whether one of them names tag libraries itself
    Searching {
        directories: Vec<SystemPathBuf>,
        of_apps: Vec<SystemPathBuf>,
        names_libraries: bool,
    },
}

/// the engines of one settings module, or `None` where they can't all be read
fn engines_of(db: &dyn Db, settings: File) -> Option<Engines> {
    let mut reader = Settings::new(db);

    let (true, engines) = reader.named_list(settings, TEMPLATES_SETTING)? else {
        return Some(Engines::Unbound);
    };

    let mut directories = Vec::new();
    let mut of_apps = Vec::new();
    let mut searches_apps = false;
    let mut names_libraries = false;

    for (file, engine) in engines {
        for (file, engine) in reader.dicts(file, &engine)? {
            let mut backend = false;

            for (key, value) in &engine {
                match key.as_str() {
                    "BACKEND" => {
                        backend = true;
                        if reader.strings(file, value)? != [DJANGO_BACKEND] {
                            return None;
                        }
                    }
                    "DIRS" => {
                        for (file, directory) in reader.list(file, value)? {
                            directories.extend(reader.directories(file, &directory)?);
                        }
                    }
                    // whatever isn't written `False` may be on, and an app's
                    // directory too many takes nothing away
                    "APP_DIRS" => searches_apps |= !matches!(value, Value::Bool(false)),
                    "OPTIONS" => {
                        for (_, options) in reader.dicts(file, value)? {
                            // loaders named by hand load from wherever they say
                            if options.iter().any(|(option, _)| option == "loaders") {
                                return None;
                            }
                            names_libraries |=
                                options.iter().any(|(option, _)| option == "libraries");
                        }
                    }
                    _ => {}
                }
            }

            if !backend {
                return None;
            }
        }
    }

    if searches_apps {
        let (true, apps) = reader.named_list(settings, INSTALLED_APPS_SETTING)? else {
            return None;
        };
        for (file, app) in apps {
            let [app] = &*reader.strings(file, &app)? else {
                return None;
            };
            for directory in app_directories(db, settings, app)? {
                of_apps.push(directory.join(TEMPLATE_DIRECTORY));
            }
        }
    }

    Some(Engines::Searching {
        directories,
        of_apps,
        names_libraries,
    })
}

/// the directory of the app an `INSTALLED_APPS` entry installs
///
/// an entry names the app's module or a configuration class, and either way the
/// app is the module the configuration's `name` says. a module with an `apps`
/// submodule has its configuration picked from the classes there, so each of
/// them is read: which one django picks changes nothing where every one that it
/// could pick is in the answer
fn app_directories(db: &dyn Db, settings: File, entry: &str) -> Option<Vec<SystemPathBuf>> {
    let (directory, configurations) = configurations(db, settings, entry)?;

    let Some(directory) = directory else {
        let [configuration] = configurations.as_slice() else {
            return None;
        };
        let Configuration::Of(app) = configuration_of(db, settings, configuration)? else {
            return None;
        };

        return Some(vec![module_directory(
            db,
            settings,
            &ModuleName::new(&app)?,
        )?]);
    };

    let mut directories = vec![directory];
    for configuration in &configurations {
        if let Configuration::Of(app) = configuration_of(db, settings, configuration)? {
            directories.push(module_directory(db, settings, &ModuleName::new(&app)?)?);
        }
    }

    Some(directories)
}

/// the classes an `INSTALLED_APPS` entry may take its app's configuration from,
/// and the directory of the module it names where it names a module
///
/// an entry that names a class takes that one, and an entry that names a module
/// takes one of the classes of the module's `apps` submodule, or none of them
pub(super) fn configurations<'db>(
    db: &'db dyn Db,
    settings: File,
    entry: &str,
) -> Option<(Option<SystemPathBuf>, Vec<ClassLineage<'db>>)> {
    let model = SemanticModel::new(db, db.program_file(settings));
    let name = ModuleName::new(entry)?;

    let Some(directory) = module_directory(db, settings, &name) else {
        // not a module, so a configuration class in one
        let (module, class) = entry.rsplit_once('.')?;
        let configuration = model
            .module_completions(&ModuleName::new(module)?)
            .into_iter()
            .find(|member| member.name == class)?
            .ty?;

        return Some((None, vec![class_lineage(db, configuration)?]));
    };

    let mut apps = name;
    apps.extend(&ModuleName::new_static(APPS_MODULE)?);
    let configurations = if model.resolve_module_name(&apps).is_some() {
        model
            .module_completions(&apps)
            .into_iter()
            .filter_map(|member| class_lineage(db, member.ty?))
            .collect()
    } else {
        Vec::new()
    };

    Some((Some(directory), configurations))
}

/// the directory django takes a module to live in: the one that holds its file
fn module_directory(db: &dyn Db, importing: File, name: &ModuleName) -> Option<SystemPathBuf> {
    let module = resolve_real_module(
        db,
        ImportingFile::File(
            importing,
            db.program_file(importing).resolver_environment(db),
        ),
        name,
    )?;

    Some(
        module
            .file(db)?
            .path(db)
            .as_system_path()?
            .parent()?
            .to_path_buf(),
    )
}

/// what a class says as an app configuration
enum Configuration {
    /// it is none, or it names no app, which django refuses
    Nothing,
    /// the module its app is
    Of(CompactString),
}

/// the module an app configuration class says its app is
///
/// `None` is a class that can't be read: one of its bases is unknown, its `name`
/// is computed, or it says where the app lives with a `path` of its own
fn configuration_of(
    db: &dyn Db,
    importing: File,
    lineage: &ClassLineage<'_>,
) -> Option<Configuration> {
    let is_base = |class: &TypeHierarchyClass<'_>| {
        file_to_module(db, class.file)
            .is_some_and(|module| (module.name(db).as_str(), class.name.as_str()) == APP_CONFIG)
    };

    let Some(base) = lineage.classes.iter().position(is_base) else {
        // with a base nothing could read, it may be a configuration all the same
        return lineage.complete.then_some(Configuration::Nothing);
    };
    if !lineage.complete {
        return None;
    }

    let mut app = None;
    for class in &lineage.classes[..base] {
        let (path, name) = class_body(db, importing, class, |body| {
            (
                assigned(body, "path").is_some(),
                assigned(body, "name").map(|bound| match bound {
                    Bound::To(Expr::StringLiteral(name)) => {
                        Some(name.value.to_str().to_compact_string())
                    }
                    _ => None,
                }),
            )
        })?;

        if path {
            return None;
        }
        if app.is_none()
            && let Some(name) = name
        {
            app = Some(name?);
        }
    }

    Some(app.map_or(Configuration::Nothing, Configuration::Of))
}

/// read the body of `class` as it is written in the module that runs
///
/// a stub declares that a class has a `name`, and only the module says which
pub(super) fn class_body<T>(
    db: &dyn Db,
    importing: File,
    class: &TypeHierarchyClass<'_>,
    read: impl FnOnce(&[Stmt]) -> T,
) -> Option<T> {
    class_statement(db, importing, class, |_, class| read(&class.body))
}

/// read the statement of `class`, decorators and all, as it is written in the module that runs,
/// with that module
pub(super) fn class_statement<T>(
    db: &dyn Db,
    importing: File,
    class: &TypeHierarchyClass<'_>,
    read: impl FnOnce(File, &ast::StmtClassDef) -> T,
) -> Option<T> {
    let module = file_to_module(db, class.file)?;
    let file = resolve_real_module(
        db,
        ImportingFile::File(
            importing,
            db.program_file(importing).resolver_environment(db),
        ),
        module.name(db),
    )?
    .file(db)?;
    let parsed = parsed_module(db, db.program_file(file).python_file(db)).load(db);

    // the class statement itself where the module is what declares the class,
    // and the one class of its name where a stub does
    if module.file(db) == Some(file) {
        let mut finder = ClassAt {
            name: class.selection_range,
            found: None,
        };
        finder.visit_body(parsed.suite());
        return finder.found.map(|class| read(file, class));
    }

    let mut found = Vec::new();
    classes_named(parsed.suite(), class.name.as_str(), &mut found);
    let [class] = found.as_slice() else {
        return None;
    };

    Some(read(file, class))
}

/// read the statement of `class` as the stub that declares it writes it, where the module that
/// runs binds nothing of its name: a class only the stub has, which no class inherits as the
/// module runs. `None` where `class` is not declared by a stub, or the module binds its name
pub(super) fn stub_only_class<T>(
    db: &dyn Db,
    importing: File,
    class: &TypeHierarchyClass<'_>,
    read: impl FnOnce(File, &ast::StmtClassDef) -> T,
) -> Option<T> {
    let module = file_to_module(db, class.file)?;
    let stub = module.file(db)?;
    let file = resolve_real_module(
        db,
        ImportingFile::File(
            importing,
            db.program_file(importing).resolver_environment(db),
        ),
        module.name(db),
    )?
    .file(db)?;
    if stub == file {
        return None;
    }
    let parsed = parsed_module(db, db.program_file(file).python_file(db)).load(db);
    if super::view_methods::bound_names(parsed.suite()).contains_key(class.name.as_str()) {
        return None;
    }

    let parsed = parsed_module(db, db.program_file(stub).python_file(db)).load(db);
    let mut finder = ClassAt {
        name: class.selection_range,
        found: None,
    };
    finder.visit_body(parsed.suite());
    finder.found.map(|class| read(stub, class))
}

/// finds the class statement whose name is written at a range
struct ClassAt<'ast> {
    name: TextRange,
    found: Option<&'ast ast::StmtClassDef>,
}

impl<'ast> Visitor<'ast> for ClassAt<'ast> {
    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        if let Stmt::ClassDef(class) = stmt
            && class.name.range() == self.name
        {
            self.found = Some(class);
        }
        walk_stmt(self, stmt);
    }
}

/// the classes named `name` the top level of `body` defines, in any branch of it
fn classes_named<'ast>(body: &'ast [Stmt], name: &str, found: &mut Vec<&'ast ast::StmtClassDef>) {
    for statement in body {
        match statement {
            Stmt::ClassDef(class) if class.name.as_str() == name => found.push(class),
            Stmt::If(conditional) => {
                classes_named(&conditional.body, name, found);
                for clause in &conditional.elif_else_clauses {
                    classes_named(&clause.body, name, found);
                }
            }
            Stmt::Try(attempt) => {
                classes_named(&attempt.body, name, found);
                for handler in &attempt.handlers {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    classes_named(&handler.body, name, found);
                }
                classes_named(&attempt.orelse, name, found);
                classes_named(&attempt.finalbody, name, found);
            }
            _ => {}
        }
    }
}

/// how a class body binds a name
pub(super) enum Bound<'ast> {
    /// `name = value`, at the top of the body
    To(&'ast Expr),
    /// any other way: a method, a class, an assignment in a branch
    Otherwise,
}

/// how a class body binds `name`, by the last statement that does, or `None`
/// where none does
pub(super) fn assigned<'ast>(body: &'ast [Stmt], name: &str) -> Option<Bound<'ast>> {
    let mut found = None;

    for statement in body {
        match statement {
            Stmt::Assign(assign) => {
                for target in &assign.targets {
                    if matches!(target, Expr::Name(target) if target.id == name) {
                        found = Some(match assign.targets.as_slice() {
                            [_] => Bound::To(&assign.value),
                            _ => Bound::Otherwise,
                        });
                    }
                }
            }
            Stmt::AnnAssign(assign) => {
                if matches!(&*assign.target, Expr::Name(target) if target.id == name)
                    && let Some(value) = assign.value.as_deref()
                {
                    found = Some(Bound::To(value));
                }
            }
            Stmt::FunctionDef(function) if function.name.as_str() == name => {
                found = Some(Bound::Otherwise);
            }
            Stmt::ClassDef(class) if class.name.as_str() == name => {
                found = Some(Bound::Otherwise);
            }
            Stmt::If(_) | Stmt::Try(_) | Stmt::With(_) | Stmt::For(_) | Stmt::While(_)
                if binds(statement, name) =>
            {
                found = Some(Bound::Otherwise);
            }
            _ => {}
        }
    }

    found
}

/// whether a compound statement binds `name` anywhere in it
fn binds(statement: &Stmt, name: &str) -> bool {
    struct Finder<'a> {
        name: &'a str,
        found: bool,
    }

    impl<'ast> Visitor<'ast> for Finder<'_> {
        fn visit_stmt(&mut self, stmt: &'ast Stmt) {
            match stmt {
                Stmt::FunctionDef(function) => self.found |= function.name.as_str() == self.name,
                Stmt::ClassDef(class) => self.found |= class.name.as_str() == self.name,
                _ => walk_stmt(self, stmt),
            }
        }

        fn visit_expr(&mut self, expr: &'ast Expr) {
            if let Expr::Name(target) = expr
                && target.id == self.name
                && !matches!(target.ctx, ExprContext::Load)
            {
                self.found = true;
            }
            walk_expr(self, expr);
        }
    }

    let mut finder = Finder { name, found: false };
    finder.visit_stmt(statement);
    finder.found
}

/// whether django's loaders would look for `name` as it is written
///
/// a loader joins the name onto each directory and normalises the result, so a
/// name with an empty, a `.` or a `..` segment, or one written as an absolute
/// path, is found or refused by where the join lands rather than by the name
pub(super) fn is_plain(name: &str) -> bool {
    !name.contains('\\')
        && name
            .split('/')
            .all(|segment| !matches!(segment, "" | "." | ".."))
}

/// whether one of `directories` holds a template named `name`
pub(super) fn exists(db: &dyn Db, directories: &[SystemPathBuf], name: &str) -> bool {
    directories
        .iter()
        .any(|directory| system_path_to_file(db, directory.join(name)).is_ok())
}
