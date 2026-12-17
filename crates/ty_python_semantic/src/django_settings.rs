//! the settings module a django project points `DJANGO_SETTINGS_MODULE` at
//!
//! finding it needs the project's files, which is a notion of a crate above this
//! one. what lives here is the reading of a single file and the rule that picks
//! between the files that name a module — everything except the enumeration —
//! so that the type checker, the language server's django front end and the
//! mdtest harness all land on the same module by the same rule.
//!
//! nothing here guesses. a module is only the settings module because a script
//! of the project assigns `DJANGO_SETTINGS_MODULE` to its name; a project that
//! configures settings some other way names nothing and gets nothing.

use compact_str::{CompactString, ToCompactString};
use ruff_db::files::File;
use ruff_db::parsed::parsed_module;
use ruff_db::source::source_text;
use ruff_db::system::SystemPath;
use ruff_python_ast::name::Name;
use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{self as ast, Expr, Stmt};
use ruff_text_size::{Ranged, TextRange};
use rustc_hash::FxHashSet;
use ty_module_resolver::{
    ModuleName, file_to_module, resolve_module, resolve_module_for_import_from,
};

use crate::django_registry::settings::{SettingRead, is_project_module, module_settings};
use crate::django_registry::{GLOBAL_SETTINGS, resolve_real};
use crate::place::{ModuleGlobals, imported_symbol};
use crate::types::ProgramEnvironment;
use crate::types::definition_resolution::{
    ImportAliasResolution, find_symbol_in_scope, resolve_definition,
};
use crate::types::ide_support::{ResolvedDefinition, definitions_for_name};
use crate::types::{ClassType, Type};
use crate::{Db, HasType, SemanticModel};
use ty_module_resolver::ImportingFile;
use ty_python_core::definition::{DefinitionKind, DefinitionState};
use ty_python_core::{ProgramFile, global_scope, place_table, semantic_index, use_def_map};

/// the environment variable a project names its settings module with
const SETTINGS_MODULE_VARIABLE: &str = "DJANGO_SETTINGS_MODULE";

/// the file stem of the script whose `DJANGO_SETTINGS_MODULE` is the one that counts
const SETTINGS_ENTRY_POINT: &str = "manage";

/// the module `django.conf.settings` is an instance of a class from
const SETTINGS_MODULE: &str = "django.conf";

/// the class `django.conf.settings` is an instance of
const SETTINGS_CLASS: &str = "LazySettings";

/// a file that points `DJANGO_SETTINGS_MODULE` somewhere, and where at
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub struct SettingsNaming {
    file: File,
    module: CompactString,
}

impl SettingsNaming {
    /// the file that names the module
    pub fn file(&self) -> File {
        self.file
    }
}

/// every file of `files` that names a settings module, in path order
///
/// the caller's files come in no order worth relying on, and every consumer has
/// to land on the same file twice running.
pub fn settings_namings(db: &dyn Db, files: impl IntoIterator<Item = File>) -> Vec<SettingsNaming> {
    let mut namings: Vec<SettingsNaming> = files
        .into_iter()
        // a stub sets no environment variable
        .filter(|file| !is_stub(db, *file))
        .filter_map(|file| {
            Some(SettingsNaming {
                file,
                module: settings_module_in_file(db, file).clone()?,
            })
        })
        .collect();

    namings.sort_by(|left, right| {
        left.file
            .path(db)
            .as_str()
            .cmp(right.file.path(db).as_str())
    });

    namings
}

/// the settings module the namings point `DJANGO_SETTINGS_MODULE` at
///
/// a project names it in `manage.py`, and usually again in its `wsgi.py` and
/// `asgi.py`. where they disagree it is `manage.py` that decides, since that is
/// the one a developer runs.
pub fn settings_file(db: &dyn Db, namings: &[SettingsNaming]) -> Option<File> {
    let naming = namings
        .iter()
        .find(|naming| is_entry_point(db, naming.file))
        .or_else(|| namings.first())?;

    resolve_module(
        db,
        ImportingFile::File(
            naming.file,
            crate::types::context::chosen_resolver_environment(db, naming.file),
        ),
        &ModuleName::new(&naming.module)?,
    )?
    .file(db)
}

/// the settings module each of the namings points at, `None` for one that can't be found
pub fn named_settings_files(db: &dyn Db, namings: &[SettingsNaming]) -> Vec<Option<File>> {
    namings
        .iter()
        .map(|naming| {
            resolve_module(
                db,
                ImportingFile::File(
                    naming.file,
                    crate::types::context::chosen_resolver_environment(db, naming.file),
                ),
                &ModuleName::new(&naming.module)?,
            )?
            .file(db)
        })
        .collect()
}

/// the namings that are django's own entry point, the script `manage.py test`,
/// `manage.py migrate` and the rest are run through, in path order: one for each
/// django project among the files
pub fn entry_points<'a>(
    db: &'a dyn Db,
    namings: &'a [SettingsNaming],
) -> impl Iterator<Item = &'a SettingsNaming> {
    namings
        .iter()
        .filter(move |naming| is_entry_point(db, naming.file))
}

/// whether `file` is the script django's own `startproject` writes
fn is_entry_point(db: &dyn Db, file: File) -> bool {
    file.path(db)
        .as_system_path()
        .and_then(SystemPath::file_stem)
        == Some(SETTINGS_ENTRY_POINT)
}

fn is_stub(db: &dyn Db, file: File) -> bool {
    matches!(file.path(db).extension(), Some("pyi" | "byi"))
}

/// the settings module `file` points `DJANGO_SETTINGS_MODULE` at
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
pub fn settings_module_in_file(db: &dyn Db, file: File) -> Option<CompactString> {
    if !source_text(db, file).contains(SETTINGS_MODULE_VARIABLE) {
        return None;
    }

    let parsed = parsed_module(db, crate::types::context::chosen_python_file(db, file)).load(db);
    let mut visitor = SettingsModuleVisitor { found: None };
    visitor.visit_body(parsed.suite());

    visitor.found
}

/// finds the one string that names the settings module
struct SettingsModuleVisitor {
    found: Option<CompactString>,
}

impl<'ast> Visitor<'ast> for SettingsModuleVisitor {
    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        // `os.environ["DJANGO_SETTINGS_MODULE"] = "project.settings"`
        if self.found.is_none()
            && let Stmt::Assign(assign) = stmt
            && let [Expr::Subscript(subscript)] = assign.targets.as_slice()
            && string_literal(&subscript.slice).as_deref() == Some(SETTINGS_MODULE_VARIABLE)
        {
            self.found = string_literal(&assign.value);
            return;
        }

        walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &'ast Expr) {
        // `os.environ.setdefault("DJANGO_SETTINGS_MODULE", "project.settings")`,
        // and every other two-string call that sets the variable the same way
        if self.found.is_none()
            && let Expr::Call(call) = expr
            && let [variable, module] = call.arguments.args.as_ref()
            && string_literal(variable).as_deref() == Some(SETTINGS_MODULE_VARIABLE)
        {
            self.found = string_literal(module);
            return;
        }

        walk_expr(self, expr);
    }
}

/// whether `ty` is `django.conf.settings` — the one object whose attributes are
/// the project's settings
pub(crate) fn is_settings_instance(
    db: &dyn Db,
    env: &ProgramEnvironment<'_>,
    ty: Type<'_>,
) -> bool {
    // a `LazySettings()` built by hand is inferred exactly, and the restriction
    // says nothing about which class it is
    let Type::NominalInstance(instance) = ty.erase_restriction(db) else {
        return false;
    };
    let class = instance.class(db, env).class_literal(db);

    class.name(db) == SETTINGS_CLASS
        && file_to_module(db, class.program_file(db).resolver_file(db))
            .is_some_and(|module| module.name(db) == SETTINGS_MODULE)
}

/// the type `django.conf.settings.NAME` has, read off the module the project
/// points `DJANGO_SETTINGS_MODULE` at
///
/// `None` — which leaves the stubs' `__getattr__` to answer `Any`, as it does
/// today — whenever the module cannot be reached, does not bind the name, or
/// binds it to something whose type says less than it appears to. see
/// [`describes_the_setting`].
pub(crate) fn settings_member<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    name: &Name,
) -> Option<Type<'db>> {
    // django copies a name off the settings module only when `name.isupper()`,
    // so a module's `BASE_DIR` is a setting and its `os` is not
    if !is_setting_name(name) {
        return None;
    }

    let module = db.django_settings_file()?;
    let member = imported_symbol(
        db,
        env,
        ModuleGlobals::File(ProgramFile::new(db, module, env.program(db))),
        name,
        None,
    )
    .place
    .ignore_possibly_undefined()?
    // the module assigns one deployment's value; what the setting *is* is the
    // type of that value, not the value
    .promote_numbers_in(db, env, module);

    describes_the_setting(db, env, member).then_some(member)
}

/// what the editor shows of a setting
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingSummary {
    /// django's default for it, as `django.conf.global_settings` writes the value. `None` where
    /// django gives it none
    pub default: Option<Box<str>>,
    /// whether the project's settings module sets it, `None` where that can't be told
    pub set_by_project: Option<bool>,
}

/// [`SettingSummary`] of the setting `name`, read for the file `importing`. `None` where `name`
/// isn't one django copies off a settings module, or what django's defaults make of it can't be
/// told
pub fn setting_summary(
    db: &dyn Db,
    importing: ImportingFile<'_>,
    name: &Name,
) -> Option<SettingSummary> {
    if !is_setting_name(name) {
        return None;
    }
    let defaults = resolve_real(db, importing, GLOBAL_SETTINGS)?;
    let default = match module_settings(db, defaults).read(name) {
        SettingRead::Unbound => None,
        SettingRead::Bound(_) => Some(written_value(db, defaults, name)?),
        SettingRead::Unknown => return None,
    };
    let set_by_project = db.django_settings_file().and_then(|settings| {
        match module_settings(db, settings).read(name) {
            SettingRead::Unbound => Some(false),
            SettingRead::Bound(_) => Some(true),
            SettingRead::Unknown => None,
        }
    });
    Some(SettingSummary {
        default,
        set_by_project,
    })
}

/// the setting `expression` names: an attribute of `django.conf.settings`, a global the
/// project's settings module binds, or a global of a module the settings module takes it from by
/// an import
pub fn setting_at(model: &SemanticModel<'_>, expression: ast::ExprRef<'_>) -> Option<Name> {
    let db = model.db();
    let name = match expression {
        ast::ExprRef::Attribute(attribute) => {
            let holder = attribute.value.inferred_type(model)?;
            is_settings_instance(db, &model.program_environment(), holder)
                .then(|| attribute.attr.id.clone())?
        }
        ast::ExprRef::Name(name) => {
            let settings = db.django_settings_file()?;
            if model.resolves_to_module_scope(name) != Some(true) {
                return None;
            }
            // a global of a module the settings module takes the name from by an import
            if model.file() != settings {
                // a store is the binding it makes, where a load reads whatever reaches it,
                // which in a module that star-imports the settings module is the settings
                // module's own
                let bound = if name.ctx.is_store() {
                    semantic_index(db, model.program_file())
                        .try_definition(db, name)
                        .map(ResolvedDefinition::Definition)
                        .into_iter()
                        .collect()
                } else {
                    definitions_for_name(
                        model,
                        name.id.as_str(),
                        expression.into(),
                        ImportAliasResolution::ResolveAliases,
                    )
                };
                let read = setting_definitions(model, &name.id);
                if !bound.iter().any(|definition| read.contains(definition)) {
                    return None;
                }
            }
            name.id.clone()
        }
        _ => return None,
    };
    is_setting_name(&name).then_some(name)
}

/// the definitions `settings.NAME`, read off `django.conf.settings` in `model`'s file, takes its
/// value from
///
/// django copies a setting off the settings module where the module binds it and off
/// `django.conf.global_settings` where it doesn't, so these are the bindings of the name the
/// module holds once it has run, with one it gets by a star import followed to the module that
/// writes it, or django's default where the module binds no such name. empty where no module is
/// the settings module, `name` isn't a setting, or what the module binds it to can't be told
pub fn setting_definitions<'db>(
    model: &SemanticModel<'db>,
    name: &str,
) -> Vec<ResolvedDefinition<'db>> {
    definitions_of_setting(model, name, ImportAliasResolution::ResolveAliases)
}

/// [`setting_definitions`], with an import of the name in the settings module kept or followed
/// as `alias_resolution` says
fn definitions_of_setting<'db>(
    model: &SemanticModel<'db>,
    name: &str,
    alias_resolution: ImportAliasResolution,
) -> Vec<ResolvedDefinition<'db>> {
    let db = model.db();
    if !is_setting_name(name) {
        return Vec::new();
    }
    let Some(settings) = db.django_settings_file() else {
        return Vec::new();
    };
    let env = model.program_environment();
    let module = ProgramFile::new(db, settings, env.program(db));
    let bound = live_bindings(
        db,
        &env,
        module,
        name,
        alias_resolution,
        &mut FxHashSet::default(),
    );
    if !bound.is_empty() {
        return bound;
    }
    // a name the module deletes, or binds only from a function that declares it `global`, may
    // or may not be bound once the module has run
    let table = place_table(db, global_scope(db, module));
    if table.symbol_id(name).is_some() {
        return Vec::new();
    }
    match module_settings(db, settings).read(name) {
        SettingRead::Unbound => setting_default_definitions(model, name),
        SettingRead::Bound(_) | SettingRead::Unknown => Vec::new(),
    }
}

/// the definitions `django.conf.global_settings` gives the setting `name` its default by, found
/// for `model`'s file. empty where `name` isn't a setting or django gives it no default
pub fn setting_default_definitions<'db>(
    model: &SemanticModel<'db>,
    name: &str,
) -> Vec<ResolvedDefinition<'db>> {
    let db = model.db();
    if !is_setting_name(name) {
        return Vec::new();
    }
    let Some(defaults) = resolve_real(
        db,
        model.program_file().as_importing_file(db),
        GLOBAL_SETTINGS,
    ) else {
        return Vec::new();
    };
    let env = model.program_environment();
    let module = ProgramFile::new(db, defaults, env.program(db));
    live_bindings(
        db,
        &env,
        module,
        name,
        ImportAliasResolution::ResolveAliases,
        &mut FxHashSet::default(),
    )
}

/// the bindings of the global `name` that `module` holds once it has run, a binding by a star
/// import followed to the bindings the imported module holds
fn live_bindings<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    module: ProgramFile<'db>,
    name: &str,
    alias_resolution: ImportAliasResolution,
    visited: &mut FxHashSet<ProgramFile<'db>>,
) -> Vec<ResolvedDefinition<'db>> {
    if !visited.insert(module) {
        return Vec::new();
    }
    let scope = global_scope(db, module);
    let Some(symbol) = place_table(db, scope).symbol_id(name) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for binding in use_def_map(db, scope).end_of_scope_symbol_bindings(symbol) {
        let Some(definition) = binding.binding.definition() else {
            continue;
        };
        let DefinitionKind::StarImport(star_import) = definition.kind(db) else {
            found.extend(resolve_definition(
                db,
                env,
                definition,
                Some(name),
                alias_resolution,
            ));
            continue;
        };
        let parsed = parsed_module(db, module.python_file(db)).load(db);
        let imported = resolve_module_for_import_from(
            db,
            module.as_importing_file(db),
            star_import.import(&parsed),
        )
        .and_then(|imported| imported.file(db));
        if let Some(imported) = imported {
            let imported = ProgramFile::new(db, imported, env.program(db));
            found.extend(live_bindings(
                db,
                env,
                imported,
                name,
                alias_resolution,
                visited,
            ));
        }
    }
    found
}

/// the definitions a read of a setting off `django.conf.settings` takes its value from, see
/// [`setting_definitions`]. `None` for an expression that isn't such a read, and for one of a
/// setting whose definitions can't be told
pub fn setting_read_definitions<'db>(
    model: &SemanticModel<'db>,
    expression: ast::ExprRef<'_>,
    alias_resolution: ImportAliasResolution,
) -> Option<Vec<ResolvedDefinition<'db>>> {
    if !expression.is_attribute_expr() {
        return None;
    }
    let name = setting_at(model, expression)?;
    let definitions = definitions_of_setting(model, &name, alias_resolution);
    (!definitions.is_empty()).then_some(definitions)
}

/// every setting django gives a default in `django.conf.global_settings`, found for `model`'s
/// file, in the order the module binds them
pub fn default_setting_names(model: &SemanticModel<'_>) -> Vec<Name> {
    let db = model.db();
    let Some(defaults) = resolve_real(
        db,
        model.program_file().as_importing_file(db),
        GLOBAL_SETTINGS,
    ) else {
        return Vec::new();
    };
    let scope = global_scope(db, db.program_file(defaults));
    place_table(db, scope)
        .symbols()
        .filter(|symbol| symbol.is_bound() && is_setting_name(symbol.name()))
        .map(|symbol| symbol.name().clone())
        .collect()
}

/// how a global `file` binds at its top level reaches the settings module, `None` where none
/// does: `file` is the settings module, or a module of the project's the settings module gets
/// every global of by star imports
///
/// a module that binds `__all__` gives a star import of it only the names it lists, and a
/// basedpython module gives one only the names it binds itself, so neither passes on what it
/// gets by a star import of its own
pub fn settings_writes(db: &dyn Db, file: File) -> Option<SettingsWrites> {
    let settings = db.django_settings_file()?;
    let mut writes = SettingsWrites {
        star_imports: Vec::new(),
    };
    let mut path = Vec::new();
    find_star_import_paths(db, settings, file, &mut path, &mut writes).then_some(writes)
}

/// the star imports a global of a split settings module takes on its way to the settings
/// module, every one of each way there is
#[derive(Debug)]
pub struct SettingsWrites {
    star_imports: Vec<(File, TextRange)>,
}

impl SettingsWrites {
    /// whether the settings module takes `name` off the module these are the writes of, were it
    /// to bind it: no module on the way binds the name itself after the star import it gets the
    /// module's globals by, which would hide it
    pub fn reach(&self, db: &dyn Db, name: &str) -> bool {
        self.star_imports.iter().all(|(module, import)| {
            let program_file = db.program_file(*module);
            let parsed = parsed_module(db, program_file.python_file(db)).load(db);
            find_symbol_in_scope(db, global_scope(db, program_file), name)
                .iter()
                .all(|definition| definition.full_range(db, &parsed).start() < import.end())
        })
    }
}

/// adds to `writes` the star imports of each way from `module` to `file`, `path` being the ones
/// taken to reach `module`, and says whether there is one
fn find_star_import_paths(
    db: &dyn Db,
    module: File,
    file: File,
    path: &mut Vec<(File, TextRange)>,
    writes: &mut SettingsWrites,
) -> bool {
    if module == file {
        writes.star_imports.extend(path.iter().copied());
        return true;
    }
    if path.iter().any(|(importing, _)| *importing == module)
        || (!path.is_empty() && module.source_type(db).is_basedpython())
    {
        return false;
    }
    let mut found = false;
    for (imported, import) in star_imported_modules(db, module) {
        if !is_project_module(db, imported) || binds_dunder_all(db, imported) {
            continue;
        }
        path.push((module, import));
        found |= find_star_import_paths(db, imported, file, path, writes);
        path.pop();
    }
    found
}

/// the modules the top level of `file` star-imports from, with the import of each
fn star_imported_modules(db: &dyn Db, file: File) -> Vec<(File, TextRange)> {
    struct StarImports<'a> {
        found: Vec<&'a ast::StmtImportFrom>,
    }

    impl<'a> Visitor<'a> for StarImports<'a> {
        fn visit_stmt(&mut self, stmt: &'a Stmt) {
            match stmt {
                // what a function or a class body imports is its own
                Stmt::FunctionDef(_) | Stmt::ClassDef(_) => {}
                Stmt::ImportFrom(import)
                    if import.names.iter().any(|alias| alias.name.as_str() == "*") =>
                {
                    self.found.push(import);
                }
                _ => walk_stmt(self, stmt),
            }
        }

        fn visit_expr(&mut self, _expr: &'a Expr) {}
    }

    let parsed = parsed_module(db, crate::types::context::chosen_python_file(db, file)).load(db);
    let mut imports = StarImports { found: Vec::new() };
    imports.visit_body(parsed.suite());
    let importing = ImportingFile::File(
        file,
        crate::types::context::chosen_resolver_environment(db, file),
    );
    imports
        .found
        .into_iter()
        .filter_map(|import| {
            let imported = resolve_module_for_import_from(db, importing, import)?.file(db)?;
            Some((imported, import.range()))
        })
        .collect()
}

/// whether the top level of `file` binds `__all__`
fn binds_dunder_all(db: &dyn Db, file: File) -> bool {
    let table = place_table(db, global_scope(db, db.program_file(file)));
    table
        .symbol_id("__all__")
        .is_some_and(|symbol| table.symbol(symbol).is_bound())
}

/// the text of the value the one top-level assignment of `name` in `file` gives it
fn written_value(db: &dyn Db, file: File, name: &str) -> Option<Box<str>> {
    let program_file = db.program_file(file);
    let scope = global_scope(db, program_file);
    let symbol = place_table(db, scope).symbol_id(name)?;
    let DefinitionState::Defined(definition) = use_def_map(db, scope)
        .end_of_scope_symbol_bindings(symbol)
        .as_single()?
        .binding
    else {
        return None;
    };
    let module = parsed_module(db, program_file.python_file(db)).load(db);
    let value = match definition.kind(db) {
        DefinitionKind::Assignment(assignment) => assignment.value(&module),
        DefinitionKind::AnnotatedAssignment(assignment) => assignment.value(&module)?,
        _ => return None,
    };
    Some(source_text(db, file)[value.range()].into())
}

/// python's `str.isupper`, which is the test django copies a name by
pub fn is_setting_name(name: &str) -> bool {
    let mut cased = false;
    for character in name.chars() {
        if character.is_lowercase() {
            return false;
        }
        cased |= character.is_uppercase();
    }
    cased
}

/// whether a settings module's binding says what the setting is, rather than
/// only what this deployment happens to put in it
///
/// a container literal is the second kind. `DATABASES = {"default": {"ENGINE":
/// ..., "NAME": ...}}` infers `dict[str, dict[str, str]]`, but django's contract
/// is that anything may read and write keys the literal never mentions —
/// `settings.DATABASES[alias]["TEST"]["USER"]` is django's own code — so the
/// inferred element types are narrower than the setting. a value whose type
/// carries no arguments has no such gap: `ROOT_URLCONF = "project.urls"` is a
/// `str` and there is nothing about the string's contents to be too narrow
/// about.
fn describes_the_setting(db: &dyn Db, env: &ProgramEnvironment<'_>, ty: Type<'_>) -> bool {
    match ty {
        Type::NominalInstance(instance) => {
            matches!(instance.class(db, env), ClassType::NonGeneric(_))
        }
        Type::Union(union) => union
            .elements(db)
            .iter()
            .all(|element| describes_the_setting(db, env, *element)),
        _ => false,
    }
}

fn string_literal(expr: &Expr) -> Option<CompactString> {
    match expr {
        Expr::StringLiteral(literal) => Some(literal.value.to_str().to_compact_string()),
        _ => None,
    }
}
