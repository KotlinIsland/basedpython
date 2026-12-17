//! what each module of the project may give the values pytest passes the tests of other modules,
//! read off its syntax and the modules its imports resolve to, without inferring it
//!
//! a run of pytest may name any module of the project on its command line, and pytest then collects
//! tests from it whatever its name and wherever it is. so the values a `parametrize` mark passes a
//! test, or the values a fixture is passed as `request.param`, are read in every module that may
//! collect the test or pass the fixture's name. reading a module's tests infers what it binds, so
//! the modules read are only those this index selects:
//!
//! - a module that holds a test, or the class it is collected under, imports the module that
//!   defines it, maybe through others: it is among the modules that import that module (see
//!   [`importing_modules`]). a binding that is not a resolved import holds only what cannot be seen,
//!   as everywhere else, and an import that does not resolve binds nothing
//! - a module that passes a name indirectly writes the name in the `argnames` of a call given
//!   `indirect`, or more than two arguments by position, or writes names that are not read there
//! - a module that may hand a fixture the parameter another fixture of its name is passed declares
//!   a function that asks for `request` or for its own name, or one a decorator gives `params`, or
//!   binds a name to what another name holds, as an import under another name does
//!
//! each module's index is its own query, so editing a module invalidates its entry alone, and what
//! read the index is read again only where the entry changes

use ruff_db::files::File;
use ruff_db::parsed::parsed_module;
use ruff_python_ast::name::Name;
use ruff_python_ast::statement_visitor::{StatementVisitor, walk_stmt};
use ruff_python_ast::visitor::{Visitor, walk_expr};
use ruff_python_ast::{self as ast};
use rustc_hash::FxHashMap;
use ty_module_resolver::{ImportingFile, ModuleName, resolve_real_module};
use ty_python_core::{Program, ProgramFile};

use super::COLLECTED_EXTENSIONS;
use crate::{Db, FxIndexSet};

/// names a module may give, or any
#[derive(Debug, Clone, Default, Eq, PartialEq, get_size2::GetSize)]
pub(super) enum IndexedNames {
    Names(Box<[Name]>),
    #[default]
    None,
    Any,
}

impl IndexedNames {
    /// whether one of `names` may be among these
    pub(super) fn may_contain(&self, names: &[Name]) -> bool {
        match self {
            Self::Names(given) => given.iter().any(|name| names.contains(name)),
            Self::None => false,
            Self::Any => true,
        }
    }
}

/// what one module may give (see the module docs)
#[derive(Debug, Default, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct ModuleIndex {
    /// the modules its imports resolve to
    imports: Box<[File]>,
    /// the names it may pass indirectly
    pub(super) indirect: IndexedNames,
    /// the names under which it may declare or bind a fixture that may hand another fixture of
    /// the name its parameter
    pub(super) handing: IndexedNames,
    /// what it binds a name to that another name holds, which binds a fixture under it too
    bindings: Box<[Rebinding]>,
}

impl ModuleIndex {
    /// the modules its imports resolve to
    pub(super) fn imports(&self) -> &[File] {
        &self.imports
    }
}

/// a name a module binds to what another name holds
#[derive(Debug, Clone, Eq, PartialEq, get_size2::GetSize)]
struct Rebinding {
    /// where the name it reads is bound
    source: RebindingSource,
    /// the name it reads, `None` for every name a star import reads
    read: Option<Name>,
    /// the name it binds, `None` for the name it reads
    bound: Option<Name>,
}

/// where a name a module reads to bind another is bound
#[derive(Debug, Clone, Copy, Eq, PartialEq, get_size2::GetSize)]
enum RebindingSource {
    /// the module an import resolves to
    Module(File),
    /// the module itself
    Own,
    /// a module an attribute is read off, which is not read
    Any,
}

#[derive(Default)]
struct NamesBuilder {
    names: Vec<Name>,
    any: bool,
}

impl NamesBuilder {
    fn add(&mut self, name: &str) {
        if !self.names.iter().any(|known| known == name) {
            self.names.push(Name::new(name));
        }
    }

    fn finish(self) -> IndexedNames {
        if self.any {
            IndexedNames::Any
        } else if self.names.is_empty() {
            IndexedNames::None
        } else {
            IndexedNames::Names(self.names.into_boxed_slice())
        }
    }
}

/// the index of `file` (see the module docs)
#[salsa::tracked(returns(ref), heap_size = ruff_memory_usage::heap_size)]
pub(super) fn module_index<'db>(db: &'db dyn Db, file: ProgramFile<'db>) -> ModuleIndex {
    let _home = super::project::HomeComputation::enter("pytest::project_index::module_index");
    let module = parsed_module(db, file.python_file(db)).load(db);
    let mut indexer = Indexer {
        db,
        file,
        imports: FxIndexSet::default(),
        indirect: NamesBuilder::default(),
        handing: NamesBuilder::default(),
        bindings: Vec::new(),
    };
    indexer.visit_body(module.suite());
    ModuleIndex {
        imports: indexer.imports.into_iter().collect(),
        indirect: indexer.indirect.finish(),
        handing: indexer.handing.finish(),
        bindings: indexer.bindings.into_boxed_slice(),
    }
}

struct Indexer<'db> {
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    imports: FxIndexSet<File>,
    indirect: NamesBuilder,
    handing: NamesBuilder,
    bindings: Vec<Rebinding>,
}

impl Indexer<'_> {
    fn import(&mut self, name: &ModuleName) -> Option<File> {
        let importing = ImportingFile::File(
            self.file.file(self.db),
            self.file.resolver_environment(self.db),
        );
        let file = resolve_real_module(self.db, importing, name)
            .and_then(|module| module.file(self.db))?;
        self.imports.insert(file);
        Some(file)
    }

    /// the names `argnames` of a call that may pass them indirectly writes
    fn argnames(&mut self, argnames: Option<&ast::Expr>) {
        match argnames {
            Some(ast::Expr::StringLiteral(literal)) => {
                for name in literal.value.to_str().split(',') {
                    let name = name.trim();
                    if !name.is_empty() {
                        self.indirect.add(name);
                    }
                }
            }
            Some(
                ast::Expr::List(ast::ExprList { elts, .. })
                | ast::Expr::Tuple(ast::ExprTuple { elts, .. }),
            ) => {
                for element in elts {
                    match element {
                        ast::Expr::StringLiteral(literal) => {
                            self.indirect.add(literal.value.to_str().trim());
                        }
                        _ => self.indirect.any = true,
                    }
                }
            }
            _ => self.indirect.any = true,
        }
    }
}

impl<'ast> StatementVisitor<'ast> for Indexer<'_> {
    fn visit_stmt(&mut self, statement: &'ast ast::Stmt) {
        match statement {
            ast::Stmt::Import(import) => {
                for alias in &import.names {
                    if let Some(name) = ModuleName::new(&alias.name) {
                        self.import(&name);
                    }
                }
            }
            ast::Stmt::ImportFrom(import) => {
                let importing = ImportingFile::File(
                    self.file.file(self.db),
                    self.file.resolver_environment(self.db),
                );
                if let Ok(module) = ModuleName::from_import_statement(self.db, importing, import) {
                    let source = self.import(&module);
                    for alias in &import.names {
                        if let Some(source) = source {
                            self.bindings.push(Rebinding {
                                source: RebindingSource::Module(source),
                                read: (&alias.name != "*").then(|| alias.name.id.clone()),
                                bound: alias.asname.as_ref().map(|asname| asname.id.clone()),
                            });
                        }
                        // `from package import module` imports the submodule where the package
                        // binds no attribute of its name
                        if let Some(name) = ModuleName::new(&alias.name) {
                            self.import(&module.join(&name));
                        }
                        // an import under another name may bind a fixture under that name
                        if let Some(asname) = &alias.asname {
                            self.handing.add(asname);
                        }
                    }
                }
            }
            ast::Stmt::FunctionDef(function) => {
                let asks_for_own = |name: &str| {
                    function
                        .parameters
                        .iter()
                        .any(|parameter| parameter.name().as_str() == name)
                };
                let given_params = function.decorator_list.iter().any(|decorator| {
                    matches!(&decorator.expression, ast::Expr::Call(call)
                    if call.arguments.keywords.iter().any(|keyword| {
                        keyword.arg.as_ref().is_none_or(|arg| arg == "params")
                    }))
                });
                if asks_for_own("request") || asks_for_own(&function.name.id) || given_params {
                    self.handing.add(&function.name.id);
                    for decorator in &function.decorator_list {
                        let ast::Expr::Call(call) = &decorator.expression else {
                            continue;
                        };
                        for keyword in &call.arguments.keywords {
                            match (keyword.arg.as_ref(), &keyword.value) {
                                (Some(arg), ast::Expr::StringLiteral(literal)) if arg == "name" => {
                                    self.handing.add(literal.value.to_str());
                                }
                                (Some(arg), _) if arg != "name" => {}
                                _ => self.handing.any = true,
                            }
                        }
                    }
                }
            }
            // a name bound to what another holds may bind a fixture under it
            ast::Stmt::Assign(assign)
                if let Some((source, read)) = rebinding_read(&assign.value) =>
            {
                for target in &assign.targets {
                    match target {
                        ast::Expr::Name(name) => {
                            self.handing.add(&name.id);
                            self.bindings.push(Rebinding {
                                source,
                                read: Some(read.clone()),
                                bound: Some(name.id.clone()),
                            });
                        }
                        _ => self.handing.any = true,
                    }
                }
            }
            _ => {}
        }
        // the calls of the expressions the statement holds, its body's left to the statements
        let mut calls = Calls { indexer: self };
        ruff_python_ast::visitor::walk_stmt(
            &mut StatementExpressions { calls: &mut calls },
            statement,
        );
        walk_stmt(self, statement);
    }
}

/// where the name a binding of `value` reads is bound, and the name, where `value` is a name or an
/// attribute
fn rebinding_read(value: &ast::Expr) -> Option<(RebindingSource, Name)> {
    match value {
        ast::Expr::Name(name) => Some((RebindingSource::Own, name.id.clone())),
        ast::Expr::Attribute(attribute) => Some((RebindingSource::Any, attribute.attr.id.clone())),
        _ => None,
    }
}

/// visits the expressions a statement holds directly, leaving the statements in its body to the
/// statement visitor
struct StatementExpressions<'a, 'b, 'db> {
    calls: &'a mut Calls<'b, 'db>,
}

impl<'ast> Visitor<'ast> for StatementExpressions<'_, '_, '_> {
    fn visit_stmt(&mut self, _statement: &'ast ast::Stmt) {}

    fn visit_expr(&mut self, expression: &'ast ast::Expr) {
        self.calls.visit_expr(expression);
    }
}

/// reads the calls an expression holds that may pass names indirectly
struct Calls<'a, 'db> {
    indexer: &'a mut Indexer<'db>,
}

impl<'ast> Visitor<'ast> for Calls<'_, '_> {
    fn visit_expr(&mut self, expression: &'ast ast::Expr) {
        if let ast::Expr::Call(call) = expression {
            let arguments = &call.arguments;
            let passes_indirectly = arguments.args.len() > 2
                || arguments.args.iter().any(ast::Expr::is_starred_expr)
                || arguments
                    .keywords
                    .iter()
                    .any(|keyword| keyword.arg.as_ref().is_none_or(|arg| arg == "indirect"));
            if passes_indirectly {
                let argnames = arguments.find_argument_value("argnames", 0);
                if arguments
                    .args
                    .first()
                    .is_some_and(ast::Expr::is_starred_expr)
                {
                    self.indexer.indirect.any = true;
                } else {
                    self.indexer.argnames(argnames);
                }
            }
        }
        walk_expr(self, expression);
    }
}

/// for each module of the project, the modules of the project its imports resolve to import it,
/// `None` where the project's files are not known
fn project_importers<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
) -> Option<&'db FxHashMap<File, Box<[File]>>> {
    super::project::assert_outside_home("pytest::project_index::project_importers");
    project_importers_query(db, program)
}

/// see [`project_importers`]
#[salsa::tracked(returns(as_ref), heap_size = ruff_memory_usage::heap_size)]
fn project_importers_query<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
) -> Option<FxHashMap<File, Box<[File]>>> {
    let mut importers: FxHashMap<File, Vec<File>> = FxHashMap::default();
    for file in project_modules(db, program)? {
        for imported in &*module_index(db, file).imports {
            importers.entry(*imported).or_default().push(file.file(db));
        }
    }
    let mut importers: FxHashMap<File, Box<[File]>> = importers
        .into_iter()
        .map(|(file, importing)| (file, importing.into_boxed_slice()))
        .collect();
    importers.shrink_to_fit();
    Some(importers)
}

/// the modules of the project a run of pytest may collect tests from, `None` where the project's
/// files are not known
pub(super) fn project_modules<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
) -> Option<impl Iterator<Item = ProgramFile<'db>> + 'db> {
    let files = db.project_files()?;
    Some(
        files
            .iter()
            .filter(move |file| {
                file.path(db)
                    .extension()
                    .is_some_and(|extension| COLLECTED_EXTENSIONS.contains(&extension))
            })
            .map(move |file| ProgramFile::new(db, *file, program)),
    )
}

/// `modules` with every module of the project that imports one of them, maybe through others, in
/// the order they are found, `None` where the project's files are not known
pub(super) fn importing_modules<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
    modules: impl IntoIterator<Item = ProgramFile<'db>>,
) -> Option<Vec<ProgramFile<'db>>> {
    let importers = project_importers(db, program)?;
    let mut found: FxIndexSet<ProgramFile<'db>> = modules.into_iter().collect();
    let mut index = 0;
    while let Some(module) = found.get_index(index).copied() {
        index += 1;
        for importer in importers.get(&module.file(db)).into_iter().flatten() {
            found.insert(ProgramFile::new(db, *importer, program));
        }
    }
    Some(found.into_iter().collect())
}

/// the names the modules of the project bind what `name` of `module` holds to, `name` among
/// them: through an import, under its own name or another, a star import, or an assignment of the
/// name, or of an attribute of that name of any module. `None` where the project's files are not
/// known
pub(super) fn bound_names<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
    module: ProgramFile<'db>,
    name: &Name,
) -> Option<Vec<Name>> {
    let modules: Vec<ProgramFile<'db>> = project_modules(db, program)?.collect();
    let mut bound: FxIndexSet<(File, Name)> = FxIndexSet::default();
    bound.insert((module.file(db), name.clone()));
    let mut index = 0;
    while let Some((file, held)) = bound.get_index(index).cloned() {
        index += 1;
        for binder in &modules {
            for rebinding in &*module_index(db, *binder).bindings {
                let reads = match rebinding.source {
                    RebindingSource::Module(source) => source == file,
                    RebindingSource::Own => binder.file(db) == file,
                    RebindingSource::Any => true,
                };
                if reads && rebinding.read.as_ref().is_none_or(|read| *read == held) {
                    let new = rebinding.bound.clone().unwrap_or_else(|| held.clone());
                    bound.insert((binder.file(db), new));
                }
            }
        }
    }
    let mut names: Vec<Name> = Vec::new();
    for (_, name) in bound {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    Some(names)
}
