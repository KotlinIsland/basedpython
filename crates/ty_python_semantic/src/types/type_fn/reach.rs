//! Which types it takes an application of a `type def` to know.
//!
//! Asking the checker what an alias stands for, or what the members of a class are, evaluates the
//! applications they are written with. So before a body is told such a thing, this follows the
//! names that the definitions are written with, which infers nothing. A name is every definition of
//! the file that is called that, whatever scope it is in, so more may be followed than is meant.

use ruff_db::parsed::parsed_module;
use ruff_python_ast::name::Name;
use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt, walk_type_param};
use ruff_python_ast::{self as ast, helpers::is_type_def};
use rustc_hash::FxHashSet;
use ty_module_resolver::{ImportingFile, Module, ModuleName, SearchPath, resolve_module};
use ty_python_core::ProgramFile;

use crate::types::deferred::DeferredOperation;
use crate::types::visitor::any_over_type_including_alias_arguments;
use crate::types::{ClassLiteral, KnownInstanceType, Type, TypeAliasType, TypeVarInstance};
use crate::{Db, FxIndexMap, FxIndexSet, ProgramEnvironment};

/// What is asked of a definition.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Question {
    /// What an alias or a variable stands for.
    Value,
    /// What the members of a class are as well.
    Members,
}

/// Whether it takes an application to know what `alias` stands for.
pub(crate) fn value_applies<'db>(db: &'db dyn Db, alias: TypeAliasType<'db>) -> bool {
    let file = alias.definition(db).program_file(db);
    applies(db, Question::Value, file, alias.name(db))
}

/// Whether relating `ty` to another type may take an application, as it does where the type of a
/// member is one.
pub(crate) fn relation_applies<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> bool {
    let of_class = |class: ClassLiteral<'db>| {
        if let ClassLiteral::DynamicNamedTuple(class) = class
            && let Some(fields) = class.anchor(db).anonymous_spec()
        {
            return fields
                .fields(db)
                .iter()
                .any(|field| relation_applies(db, env, field.ty));
        }
        applies(
            db,
            Question::Members,
            class.program_file(db),
            class.name(db),
        )
    };
    let of_typevar = |typevar: TypeVarInstance<'db>| {
        typevar.definition(db).is_some_and(|definition| {
            applies(
                db,
                Question::Members,
                definition.program_file(db),
                typevar.name(db),
            )
        })
    };
    any_over_type_including_alias_arguments(db, env, ty, |ty| match ty {
        Type::Deferred(deferred) => matches!(deferred.operation(db), DeferredOperation::TypeFn),
        Type::TypeAlias(alias) | Type::KnownInstance(KnownInstanceType::TypeAliasType(alias)) => {
            let file = alias.definition(db).program_file(db);
            applies(db, Question::Members, file, alias.name(db))
        }
        Type::ClassLiteral(class) => of_class(class),
        Type::GenericAlias(alias) => of_class(alias.origin(db)),
        Type::NominalInstance(instance) => of_class(instance.class(db, env).class_literal(db)),
        Type::ProtocolInstance(protocol) => protocol
            .class_origin(db)
            .is_some_and(|class| of_class(class.class_literal(db))),
        Type::TypedDict(typed_dict) => typed_dict
            .defining_class()
            .is_some_and(|class| of_class(class.class_literal(db))),
        Type::TypeVar(typevar) => of_typevar(typevar.typevar(db)),
        Type::KnownInstance(KnownInstanceType::TypeVar(typevar)) => of_typevar(typevar),
        _ => false,
    })
}

/// Whether knowing what is called `name` in `file` takes an application that another file is written
/// with. Checking `file` on its own evaluates none of those, so the body of a `type def` does not
/// ask.
pub(crate) fn applies_elsewhere(db: &dyn Db, file: ProgramFile<'_>, name: &Name) -> bool {
    let references = file_references(db, file);
    let mut seen = FxHashSet::default();
    let mut next = vec![name];
    while let Some(name) = next.pop() {
        if !seen.insert(name) {
            continue;
        }
        let Some(definition) = references.definitions.get(name) else {
            if references
                .star_imports
                .iter()
                .any(|module| member_applies(db, *module, name))
            {
                return true;
            }
            continue;
        };
        // naming a `type def` does not apply it
        if definition.is_type_def {
            continue;
        }
        let of_modules = definition
            .all
            .iter()
            .filter_map(|module| references.definitions.get(module))
            .flat_map(|module| &module.modules)
            .any(|module| {
                definition
                    .all
                    .iter()
                    .any(|name| member_applies(db, *module, name))
            });
        if of_modules
            || definition
                .imported
                .iter()
                .any(|(file, name)| member_applies(db, *file, name))
        {
            return true;
        }
        next.extend(&definition.all);
    }
    false
}

/// Whether it takes an application to know what `name`, a member of the module `file`, is. A
/// `type def` is only named.
pub(crate) fn member_applies(db: &dyn Db, file: ProgramFile<'_>, name: &Name) -> bool {
    !is_type_def_of(db, file, name) && applies(db, Question::Members, file, name)
}

/// Whether `name` is a `type def` in `file`, or one that `file` imports.
fn is_type_def_of(db: &dyn Db, file: ProgramFile<'_>, name: &Name) -> bool {
    let mut seen = FxHashSet::default();
    let mut next = vec![(file, name)];
    while let Some((file, name)) = next.pop() {
        if !seen.insert((file, name)) {
            continue;
        }
        let references = file_references(db, file);
        let Some(definition) = references.definitions.get(name) else {
            next.extend(references.star_imports.iter().map(|module| (*module, name)));
            continue;
        };
        if definition.is_type_def {
            return true;
        }
        next.extend(definition.imported.iter().map(|(file, name)| (*file, name)));
    }
    false
}

/// Whether what is called `name` in `file` is written with an application, itself or in a
/// definition that it names.
fn applies(db: &dyn Db, question: Question, file: ProgramFile<'_>, name: &str) -> bool {
    let mut seen = FxHashSet::default();
    let mut next = vec![(file, Name::new(name))];
    while let Some((file, name)) = next.pop() {
        if !seen.insert((file, name.clone())) {
            continue;
        }
        let references = file_references(db, file);
        let Some(definition) = references.definitions.get(&name) else {
            next.extend(
                references
                    .star_imports
                    .iter()
                    .map(|module| (*module, name.clone())),
            );
            continue;
        };
        if definition.is_type_def {
            return true;
        }
        next.extend(definition.imported.iter().cloned());
        let names = match question {
            Question::Value => &definition.value,
            Question::Members => &definition.all,
        };
        for name in names {
            // `module.Name`
            if let Some(definition) = references.definitions.get(name) {
                next.extend(
                    definition
                        .modules
                        .iter()
                        .flat_map(|module| names.iter().map(|name| (*module, name.clone()))),
                );
            }
            next.push((file, name.clone()));
        }
    }
    false
}

/// The names that the definitions of a file are written with.
#[derive(Debug, Default, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
struct FileReferences<'db> {
    definitions: FxIndexMap<Name, References<'db>>,
    /// The modules of the project whose names are all imported.
    star_imports: Vec<ProgramFile<'db>>,
}

/// The names that the definitions of one name are written with.
#[derive(Debug, Default, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
struct References<'db> {
    is_type_def: bool,
    /// What an alias or a variable is given, or the bound of a type parameter.
    value: FxIndexSet<Name>,
    /// What any definition is written with, a class and a function too.
    all: FxIndexSet<Name>,
    /// The definitions of other files that are imported as this name.
    imported: Vec<(ProgramFile<'db>, Name)>,
    /// The modules that are imported as this name.
    modules: Vec<ProgramFile<'db>>,
}

// only a `type def` of the project is evaluated, so no other file is followed
#[salsa::tracked(returns(ref), heap_size = ruff_memory_usage::heap_size)]
fn file_references<'db>(db: &'db dyn Db, file: ProgramFile<'db>) -> FileReferences<'db> {
    let mut collector = ReferenceCollector {
        db,
        file,
        references: FileReferences::default(),
    };
    if collector.is_first_party(file) {
        let module = parsed_module(db, file.python_file(db)).load(db);
        collector.visit_body(module.suite());
    }
    let mut references = collector.references;
    for definition in references.definitions.values_mut() {
        definition.value.shrink_to_fit();
        definition.all.shrink_to_fit();
        definition.imported.shrink_to_fit();
        definition.modules.shrink_to_fit();
    }
    references.definitions.shrink_to_fit();
    references.star_imports.shrink_to_fit();
    references
}

struct ReferenceCollector<'db> {
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    references: FileReferences<'db>,
}

impl<'db> ReferenceCollector<'db> {
    fn is_first_party(&self, file: ProgramFile<'db>) -> bool {
        ty_module_resolver::file_to_module(self.db, file.resolver_file(self.db))
            .and_then(|module| module.search_path(self.db).map(SearchPath::is_first_party))
            .unwrap_or(false)
    }

    fn definition(&mut self, name: &Name) -> &mut References<'db> {
        self.references.definitions.entry(name.clone()).or_default()
    }

    fn importing_file(&self) -> ImportingFile<'db> {
        ImportingFile::ResolverFile(self.file.resolver_file(self.db))
    }

    /// The file of `module`, where it is one of the project.
    fn module_file(&self, module: &ModuleName) -> Option<ProgramFile<'db>> {
        let db = self.db;
        let module: Module<'db> = resolve_module(db, self.importing_file(), module)?;
        let file = ProgramFile::new(db, module.file(db)?, self.file.program(db));
        self.is_first_party(file).then_some(file)
    }

    fn add_value(&mut self, name: &Name, names: FxIndexSet<Name>) {
        let definition = self.definition(name);
        definition.all.extend(names.iter().cloned());
        definition.value.extend(names);
    }

    fn add_import(&mut self, import: &ast::StmtImport) {
        for alias in &import.names {
            let Some(module) = ModuleName::new(&alias.name) else {
                continue;
            };
            let files: Vec<_> = if alias.asname.is_some() {
                self.module_file(&module).into_iter().collect()
            } else {
                module
                    .ancestors()
                    .filter_map(|module| self.module_file(&module))
                    .collect()
            };
            let name = alias.asname.as_ref().map_or_else(
                || Name::new(module.first_component()),
                |name| name.id.clone(),
            );
            self.definition(&name).modules.extend(files);
        }
    }

    fn add_import_from(&mut self, import: &ast::StmtImportFrom) {
        let Ok(module) = ModuleName::from_import_statement(self.db, self.importing_file(), import)
        else {
            return;
        };
        let file = self.module_file(&module);
        for alias in &import.names {
            if &alias.name == "*" {
                self.references.star_imports.extend(file);
                continue;
            }
            let submodule = ModuleName::new(&alias.name).and_then(|name| {
                let mut submodule = module.clone();
                submodule.extend(&name);
                self.module_file(&submodule)
            });
            let imported = file.map(|file| (file, alias.name.id.clone()));
            let name = alias.asname.as_ref().unwrap_or(&alias.name);
            let definition = self.definition(&name.id);
            definition.modules.extend(submodule);
            definition.imported.extend(imported);
        }
    }
}

impl<'ast> Visitor<'ast> for ReferenceCollector<'_> {
    fn visit_stmt(&mut self, statement: &'ast ast::Stmt) {
        match statement {
            ast::Stmt::Import(import) => self.add_import(import),
            ast::Stmt::ImportFrom(import) => self.add_import_from(import),
            ast::Stmt::FunctionDef(function) => {
                let names = NameCollector::of(|names| walk_stmt(names, statement));
                let definition = self.definition(&function.name.id);
                definition.is_type_def |= is_type_def(function);
                definition.all.extend(names);
            }
            ast::Stmt::ClassDef(class) => {
                let names = NameCollector::of(|names| walk_stmt(names, statement));
                self.definition(&class.name.id).all.extend(names);
            }
            ast::Stmt::TypeAlias(alias) => {
                if let ast::Expr::Name(name) = &*alias.name {
                    let names = NameCollector::of(|names| walk_stmt(names, statement));
                    self.add_value(&name.id, names);
                }
            }
            ast::Stmt::Assign(assignment) => {
                let names = NameCollector::of(|names| names.visit_expr(&assignment.value));
                for name in assignment
                    .targets
                    .iter()
                    .flat_map(NameCollector::targets_of)
                {
                    self.add_value(&name, names.clone());
                }
            }
            ast::Stmt::AnnAssign(assignment) => {
                let names = NameCollector::of(|names| walk_stmt(names, statement));
                for name in NameCollector::targets_of(&assignment.target) {
                    self.add_value(&name, names.clone());
                }
            }
            _ => {}
        }
        walk_stmt(self, statement);
    }

    fn visit_type_param(&mut self, parameter: &'ast ast::TypeParam) {
        let names = NameCollector::of(|names| walk_type_param(names, parameter));
        self.add_value(&parameter.name().id, names);
        walk_type_param(self, parameter);
    }
}

/// Collects the names of what it visits, `a` and `b` of `a.b`, and those written in a string.
#[derive(Default)]
struct NameCollector {
    names: FxIndexSet<Name>,
}

impl NameCollector {
    fn of(visit: impl FnOnce(&mut Self)) -> FxIndexSet<Name> {
        let mut collector = Self::default();
        visit(&mut collector);
        collector.names
    }

    fn targets_of(target: &ast::Expr) -> FxIndexSet<Name> {
        Self::of(|names| names.visit_expr(target))
    }
}

impl<'ast> Visitor<'ast> for NameCollector {
    fn visit_stmt(&mut self, statement: &'ast ast::Stmt) {
        // a docstring names nothing
        if let ast::Stmt::Expr(expression) = statement
            && expression.value.is_string_literal_expr()
        {
            return;
        }
        walk_stmt(self, statement);
    }

    fn visit_expr(&mut self, expression: &'ast ast::Expr) {
        match expression {
            ast::Expr::Name(name) => {
                self.names.insert(name.id.clone());
            }
            ast::Expr::Attribute(attribute) => {
                self.names.insert(attribute.attr.id.clone());
            }
            ast::Expr::StringLiteral(string) => self.names.extend(
                string
                    .value
                    .to_str()
                    .split(|c: char| !c.is_alphanumeric() && c != '_')
                    .filter(|name| !name.is_empty())
                    .map(Name::new),
            ),
            _ => {}
        }
        walk_expr(self, expression);
    }
}
