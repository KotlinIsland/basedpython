//! the classes of a module that a class of another module of the project derives from
//!
//! a class another module derives from is built on what the name holds where that module
//! runs. once this module has been imported that is the emitted type, which python can
//! derive from only where it is a mutable heap type. while this module is still being
//! imported it is the interpreted definition, and a class built on that stands on a type the
//! emitted one then replaces, so `isinstance` answers `False` where python answers `True`.
//! the other module runs while this one is still being imported only where this one's
//! imports reach it, and an import python never runs reaches nothing

use std::collections::{HashMap, HashSet};

use ruff_db::files::File;
use ruff_db::parsed::parsed_module;
use ruff_python_ast::visitor::{self, Visitor};
use ruff_python_ast::{self as ast, Expr, Stmt};
use ruff_text_size::{Ranged, TextRange};
use ty_module_resolver::{ImportingFile, ModuleName, ResolverEnvironment, SearchPath};
use ty_python_core::{ProgramFile, semantic_index};
use ty_python_semantic::{Db, SemanticModel};

/// a class another module of the project derives from
pub(crate) struct DerivedElsewhere {
    /// the dotted name of one class deriving from it
    pub(crate) subclass: String,
    /// whether the module of a class deriving from it can run while this module is still
    /// being imported
    pub(crate) during_import: bool,
}

/// each class the module body writes at its top level that a class of another first-party
/// module derives from, by name. a module that is not source of the project, such as one a
/// build wrote, is no other module of it
pub(crate) fn derived_elsewhere(
    db: &dyn Db,
    model: &SemanticModel<'_>,
    suite: &[Stmt],
) -> HashMap<String, DerivedElsewhere> {
    let classes: Vec<&ast::StmtClassDef> = suite
        .iter()
        .filter_map(|statement| match statement {
            Stmt::ClassDef(class) => Some(class),
            _ => None,
        })
        .collect();
    if classes.is_empty() {
        return HashMap::new();
    }
    let ours = model.file();
    let environment = model.program_file().resolver_environment(db);
    let project = project(db, environment);
    let found: Vec<(&ast::StmtClassDef, &[(File, String)])> = classes
        .into_iter()
        .filter_map(|class| {
            let subclasses = project.subclasses.get(&(ours, class.name.range()))?;
            Some((class, subclasses.as_slice()))
        })
        .collect();
    if found.is_empty() {
        return HashMap::new();
    }
    let reached = reached_from(db, environment, project, model.program_file(), suite);
    found
        .into_iter()
        .filter_map(|(class, subclasses)| {
            let during = subclasses.iter().find(|(file, _)| reached.contains(file));
            let (_, subclass) = during.or_else(|| subclasses.first())?;
            Some((
                class.name.to_string(),
                DerivedElsewhere {
                    subclass: subclass.clone(),
                    during_import: during.is_some(),
                },
            ))
        })
        .collect()
}

/// what one pass over every first-party module of the project finds
#[derive(Debug, Default, PartialEq, Eq)]
struct Project {
    /// a class, by its file and the range of its name, and each class of another module that
    /// derives from it, with that module's file and the subclass's dotted name
    subclasses: HashMap<(File, TextRange), Vec<(File, String)>>,
    /// the modules of the project each one's import statements name, wherever they stand,
    /// leaving out the statements python never runs
    imports: HashMap<File, Vec<File>>,
    /// every module of the project
    files: HashSet<File>,
}

/// every class statement and every import of the first-party modules of the project, taken
/// once for a build rather than once for each module it lowers
#[salsa::tracked(returns(ref))]
fn project<'db>(db: &'db dyn Db, environment: ResolverEnvironment<'db>) -> Project {
    let modules = ty_module_resolver::modules_where(db, environment, |module| {
        module
            .search_path(db)
            .is_some_and(SearchPath::is_first_party)
            && module
                .file(db)
                .is_some_and(|file| db.is_project_source(file))
    });
    let mut project = Project {
        files: modules
            .iter()
            .filter_map(|module| module.file(db))
            .collect(),
        ..Project::default()
    };
    for module in &modules {
        let Some(file) = module.file(db) else {
            continue;
        };
        let program_file = db.program_file(file);
        let parsed = parsed_module(db, program_file.python_file(db)).load(db);
        let model = SemanticModel::new(db, program_file);
        let env = model.program_environment();
        let mut statements = Statements::default();
        statements.visit_body(parsed.suite());
        for class in &statements.classes {
            let Some(ty) = ty_python_semantic::basedpython_class_type(&model, class) else {
                continue;
            };
            for base in ty_python_semantic::type_hierarchy_supertypes(db, &env, ty) {
                let base_file = base.file.file(db);
                if base_file != file && project.files.contains(&base_file) {
                    project
                        .subclasses
                        .entry((base_file, base.selection_range))
                        .or_default()
                        .push((file, format!("{}.{}", module.name(db), class.name)));
                }
            }
        }
        let mut imported =
            imported_modules(db, environment, &project.files, program_file, &statements);
        imported.shrink_to_fit();
        project.imports.insert(file, imported);
    }
    project.subclasses.values_mut().for_each(Vec::shrink_to_fit);
    project.subclasses.shrink_to_fit();
    project.imports.shrink_to_fit();
    project.files.shrink_to_fit();
    project
}

/// every module of the project `ours` can import, directly or through others, while its body
/// runs
fn reached_from(
    db: &dyn Db,
    environment: ResolverEnvironment<'_>,
    project: &Project,
    ours: ProgramFile<'_>,
    suite: &[Stmt],
) -> HashSet<File> {
    let first = match project.imports.get(&ours.file(db)) {
        Some(imported) => imported.clone(),
        None => {
            let mut statements = Statements::default();
            statements.visit_body(suite);
            imported_modules(db, environment, &project.files, ours, &statements)
        }
    };
    let mut reached: HashSet<File> = HashSet::new();
    let mut pending = first;
    while let Some(file) = pending.pop() {
        if reached.insert(file)
            && let Some(imported) = project.imports.get(&file)
        {
            pending.extend(imported.iter().copied());
        }
    }
    reached
}

/// the modules of the project an import statement among `statements` names, with every
/// package above each: importing `a.b.c` runs `a` and `a.b` first, and `from a import b` runs
/// the submodule `a.b` where there is one
///
/// a statement under `if TYPE_CHECKING:`, whose body only the checker reads, imports nothing.
/// what the checker otherwise takes to be unreachable is not left out: it rules out the `else`
/// of that same test, which python runs, as surely as code after a `raise`
///
/// ```python
/// if TYPE_CHECKING:
///     from .b import Sub  # python never imports `b` here
/// ```
fn imported_modules(
    db: &dyn Db,
    environment: ResolverEnvironment<'_>,
    files: &HashSet<File>,
    program_file: ProgramFile<'_>,
    statements: &Statements<'_>,
) -> Vec<File> {
    let file = program_file.file(db);
    let importing = ImportingFile::File(file, environment);
    let resolved = |name: &ModuleName| {
        ty_module_resolver::resolve_module(db, importing, name)
            .and_then(|module| module.file(db))
            .filter(|found| *found != file && files.contains(found))
    };
    let mut imported = Vec::new();
    for (import, test) in &statements.imports {
        let mut names: Vec<ModuleName> = Vec::new();
        match import {
            Import::Plain(node) => {
                for alias in &node.names {
                    if let Some(name) = ModuleName::new(alias.name.as_str()) {
                        names.extend(name.ancestors());
                    }
                }
            }
            Import::From(node) => {
                let Ok(module) = ModuleName::from_import_statement(db, importing, node) else {
                    continue;
                };
                for alias in &node.names {
                    if let Some(imported) = ModuleName::new(alias.name.as_str()) {
                        let mut submodule = module.clone();
                        submodule.extend(&imported);
                        names.push(submodule);
                    }
                }
                names.extend(module.ancestors());
            }
        }
        let found: Vec<File> = names.iter().filter_map(resolved).collect();
        if found.is_empty() || never_runs(db, program_file, *test, import.range()) {
            continue;
        }
        for found in found {
            if !imported.contains(&found) {
                imported.push(found);
            }
        }
    }
    imported
}

/// whether the checker takes the statement at `range`, whose innermost enclosing `if` tests
/// `test`, to stand in a `TYPE_CHECKING` block
///
/// such a block is the body of an `if` or of one of its clauses, and asking the scope the
/// test stands in asks every scope around it too
fn never_runs(db: &dyn Db, file: ProgramFile<'_>, test: Option<&Expr>, range: TextRange) -> bool {
    let index = semantic_index(db, file);
    test.and_then(|test| index.try_expression_scope_id(test))
        .is_some_and(|scope| index.is_in_type_checking_block(scope, range))
}

enum Import<'a> {
    Plain(&'a ast::StmtImport),
    From(&'a ast::StmtImportFrom),
}

impl Ranged for Import<'_> {
    fn range(&self) -> TextRange {
        match self {
            Self::Plain(node) => node.range(),
            Self::From(node) => node.range(),
        }
    }
}

/// the class statements and the import statements of a module, wherever they stand, each
/// import with the test of the innermost `if` it stands in
#[derive(Default)]
struct Statements<'a> {
    classes: Vec<&'a ast::StmtClassDef>,
    imports: Vec<(Import<'a>, Option<&'a Expr>)>,
    test: Option<&'a Expr>,
}

impl<'a> Visitor<'a> for Statements<'a> {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        match stmt {
            Stmt::ClassDef(class) => self.classes.push(class),
            Stmt::Import(node) => self.imports.push((Import::Plain(node), self.test)),
            Stmt::ImportFrom(node) => self.imports.push((Import::From(node), self.test)),
            Stmt::If(node) => {
                let outer = self.test.replace(&node.test);
                visitor::walk_stmt(self, stmt);
                self.test = outer;
                return;
            }
            _ => {}
        }
        visitor::walk_stmt(self, stmt);
    }
}
