//! the classes of a module that a class of another module of the project derives from
//!
//! a class another module derives from is built on what the name holds where that module
//! runs. once this module has been imported that is the emitted type, which python can
//! derive from only where it is a mutable heap type. while this module is still being
//! imported it is the interpreted definition, and a class built on that stands on a type the
//! emitted one then replaces, so `isinstance` answers `False` where python answers `True`.
//! the other module runs while this one is still being imported only where this one's
//! imports reach it, and an import under `typing`'s own `TYPE_CHECKING`, which python never
//! runs, reaches nothing
//!
//! the class it builds is laid out over the emitted type, so it has to be one that type can
//! stand under: it is asked what a class written in this module over the same base is asked
//! about it
//!
//! what this reads is `import` and `class` statements, so some shapes go unseen. a module
//! imported by anything else — `importlib.import_module`, `__import__`, `exec` — reaches
//! nothing, and where such an import runs while this module is still being imported the
//! class it builds stands on the interpreted definition: `isinstance` against the emitted
//! type answers `False` where python answers `True`, with nothing reported. three ways of
//! writing the names the import graph reads go unseen the same way: a `TYPE_CHECKING` bound
//! from another scope through `global`, `typing.TYPE_CHECKING = True` written anywhere,
//! which both leave a test reading as `typing`'s own, and an `__all__` written through
//! `globals()`, which reads as naming nothing. and a class made by a call —
//! `type("S", (Root,), ns)`, `types.new_class` — is asked nothing: it derives from whichever
//! type the name holds, which refuses to be a base where nothing else derives from it
//!
//! a class statement whose base the checker types as `Any`, or as nothing it can name, may be
//! built over any class of any module, so every class of every other module is emitted as
//! one python can derive from

use std::collections::{HashMap, HashSet};

use ruff_db::files::File;
use ruff_db::parsed::{ParsedModuleRef, parsed_module};
use ruff_db::source::source_text;
use ruff_db::system::SystemPath;
use ruff_python_ast::visitor::{self, Visitor};
use ruff_python_ast::{self as ast, Expr, Stmt};
use ruff_text_size::{Ranged, TextRange};
use ty_module_resolver::{ImportingFile, KnownModule, ModuleName, ResolverEnvironment, SearchPath};
use ty_python_core::ProgramFile;
use ty_python_semantic::types::Type;
use ty_python_semantic::{Db, HasType, ImportAliasResolution, ResolvedDefinition, SemanticModel};

/// a class of another module of the project that derives from one of this module's,
/// directly or through other classes
pub(crate) struct Subclass {
    /// its dotted name
    pub(crate) name: String,
    /// whether its module can run while this module is still being imported
    pub(crate) during_import: bool,
    /// the module that writes it, held so its statement can be read back
    parsed: ParsedModuleRef,
    /// the range of its `class` statement there
    range: TextRange,
}

impl Subclass {
    /// the `class` statement that writes it
    pub(crate) fn statement(&self) -> Option<&ast::StmtClassDef> {
        let mut statements = Statements::default();
        statements.visit_body(self.parsed.suite());
        statements
            .classes
            .into_iter()
            .find(|class| class.range() == self.range)
    }
}

/// each class the module body writes at its top level that a class of another first-party
/// module derives from, by name, with every such class. a module that is not source of the
/// project, such as one a build wrote, is no other module of it
pub(crate) fn derived_elsewhere(
    db: &dyn Db,
    model: &SemanticModel<'_>,
    suite: &[Stmt],
) -> HashMap<String, Vec<Subclass>> {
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
    let found: Vec<(&ast::StmtClassDef, &[Derived])> = classes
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
        .map(|(class, subclasses)| {
            let subclasses = subclasses
                .iter()
                .map(|derived| Subclass {
                    name: derived.name.clone(),
                    during_import: reached.contains(&derived.file),
                    parsed: parsed_module(db, db.program_file(derived.file).python_file(db))
                        .load(db),
                    range: derived.range,
                })
                .collect();
            (class.name.to_string(), subclasses)
        })
        .collect()
}

/// whether a class of another module of the project has a base the checker types as `Any`
/// or as nothing it can name, so that any class of this module may be one it derives from
///
/// ```python
/// B: Any = Base
///
/// class Sub(B): ...  # python builds `Sub` over `Base`
/// ```
///
/// a `class` statement the module body itself runs is built over the interpreted definition
/// the name holds while the body runs, which python can always derive from. one inside a
/// function of this module runs once the emitted type stands under the name, and is not
/// read here: `def make(b: Any) -> type` writing `class Local(b)` and handed `Base` raises
/// `TypeError` where python builds the class
pub(crate) fn derived_through_an_unread_base(db: &dyn Db, model: &SemanticModel<'_>) -> bool {
    let environment = model.program_file().resolver_environment(db);
    project(db, environment)
        .unread_bases
        .iter()
        .any(|file| *file != model.file())
}

/// a class of one module of the project deriving from a class of another
#[derive(Debug, PartialEq, Eq)]
struct Derived {
    /// the module that writes it
    file: File,
    /// its dotted name, or `shop/0001_initial.py::Migration` in a file `import` has no name for
    name: String,
    /// the range of its `class` statement
    range: TextRange,
}

/// what one pass over every first-party module of the project finds
#[derive(Debug, Default, PartialEq, Eq)]
struct Project {
    /// a class, by its file and the range of its name, and each class of another module that
    /// derives from it, directly or through other classes
    subclasses: HashMap<(File, TextRange), Vec<Derived>>,
    /// the modules of the project each one's import statements name, wherever they stand,
    /// leaving out the statements python never runs
    imports: HashMap<File, Vec<File>>,
    /// every module of the project, with the name `import` has for it, which a file such as
    /// `0001_initial.py` is without
    modules: HashMap<File, Option<ModuleName>>,
    /// the modules writing a class with a base the checker can say nothing about, which may
    /// be a class of any module where python runs
    unread_bases: HashSet<File>,
}

/// every class statement and every import of the first-party modules of the project, taken
/// once for a build rather than once for each module it lowers
///
/// a file `import` has no name for is one of them: python runs `0001_initial.py` through
/// `importlib`, and a class it writes derives from what it imports as any other does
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
    let mut files: Vec<(File, Option<ModuleName>)> = modules
        .iter()
        .filter_map(|module| Some((module.file(db)?, Some(module.name(db).clone()))))
        .collect();
    let named: HashSet<File> = files.iter().map(|(file, _)| *file).collect();
    let mut unnamed: Vec<File> = db
        .project_source_files()
        .into_iter()
        .filter(|file| !named.contains(file) && !file.is_stub(db) && db.is_project_source(*file))
        .collect();
    unnamed.sort_by(|a, b| a.path(db).as_str().cmp(b.path(db).as_str()));
    files.extend(unnamed.into_iter().map(|file| (file, None)));
    let mut project = Project {
        modules: files.iter().cloned().collect(),
        ..Project::default()
    };
    for (file, name) in files {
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
            // every class it inherits from rather than only its bases: a class built over a
            // subclass of `Root` lays itself out over `Root` as surely as one built on it.
            // the order leaves out a base that is no class, such as one the checker types as
            // `type[Root]` or `Any`, so each base is also asked what class it names, and
            // what that class inherits from
            let written: Vec<_> = class
                .bases()
                .iter()
                .filter_map(|base| base.inferred_type(&model))
                .collect();
            if written.iter().any(|base| {
                base.is_dynamic()
                    || base
                        .as_union()
                        .is_some_and(|union| union.elements(db).iter().any(Type::is_dynamic))
            }) {
                project.unread_bases.insert(file);
            }
            let inherited = ty_python_semantic::type_hierarchy_mro(db, &env, ty)
                .into_iter()
                .chain(ty_python_semantic::type_hierarchy_supertypes(db, &env, ty))
                .chain(
                    written
                        .into_iter()
                        .flat_map(|base| ty_python_semantic::type_hierarchy_mro(db, &env, base)),
                );
            let mut seen = HashSet::new();
            for base in inherited {
                let base_file = base.file.file(db);
                if base_file != file
                    && project.modules.contains_key(&base_file)
                    && seen.insert((base_file, base.selection_range))
                {
                    project
                        .subclasses
                        .entry((base_file, base.selection_range))
                        .or_default()
                        .push(Derived {
                            file,
                            name: match &name {
                                Some(name) => format!("{name}.{}", class.name),
                                None => format!("{}::{}", path_in_project(db, file), class.name),
                            },
                            range: class.range(),
                        });
                }
            }
        }
        let mut imported = imported_modules(db, environment, &project.modules, &model, &statements);
        imported.shrink_to_fit();
        project.imports.insert(file, imported);
    }
    project.subclasses.values_mut().for_each(Vec::shrink_to_fit);
    project.subclasses.shrink_to_fit();
    project.imports.shrink_to_fit();
    project.modules.shrink_to_fit();
    project.unread_bases.shrink_to_fit();
    project
}

/// the path of `file` below the project root, with `/` between its components
fn path_in_project(db: &dyn Db, file: File) -> String {
    let path = file.path(db).as_str();
    db.project_root()
        .and_then(|root| SystemPath::new(path).strip_prefix(root).ok())
        .map_or(path, SystemPath::as_str)
        .replace('\\', "/")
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
            let model = SemanticModel::new(db, ours);
            imported_modules(db, environment, &project.modules, &model, &statements)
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
/// the submodule `a.b` where there is one. `from a import *` runs each submodule of `a` its
/// `__all__` names, and none where it has none
///
/// a statement in the body of an `if` or `elif` whose test is `typing`'s own `TYPE_CHECKING`,
/// which is `False` wherever python runs, imports nothing. every other test counts as one python
/// may pass, a name spelled `TYPE_CHECKING` that the module binds to something else among them
///
/// ```python
/// if TYPE_CHECKING:
///     from .b import Sub  # python never imports `b` here
/// ```
fn imported_modules(
    db: &dyn Db,
    environment: ResolverEnvironment<'_>,
    modules: &HashMap<File, Option<ModuleName>>,
    model: &SemanticModel<'_>,
    statements: &Statements<'_>,
) -> Vec<File> {
    let program_file = model.program_file();
    let file = program_file.file(db);
    let importing = ImportingFile::File(file, environment);
    let resolved = |name: &ModuleName| {
        ty_module_resolver::resolve_module(db, importing, name)
            .and_then(|module| module.file(db))
            .filter(|found| *found != file && modules.contains_key(found))
    };
    let mut imported = Vec::new();
    for (import, guards) in &statements.imports {
        let mut names: Vec<ModuleName> = Vec::new();
        let mut unnamed: Vec<File> = Vec::new();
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
                    if alias.name.as_str() == "*" {
                        let Some(package) = resolved(&module) else {
                            continue;
                        };
                        let (starred, starred_unnamed) =
                            starred_submodules(db, modules, package, &module);
                        names.extend(starred);
                        unnamed.extend(starred_unnamed.into_iter().filter(|found| *found != file));
                    } else if let Some(imported) = ModuleName::new(alias.name.as_str()) {
                        let mut submodule = module.clone();
                        submodule.extend(&imported);
                        names.push(submodule);
                    }
                }
                names.extend(module.ancestors());
            }
        }
        let found: Vec<File> = names.iter().filter_map(resolved).chain(unnamed).collect();
        if found.is_empty()
            || guards
                .iter()
                .any(|guard| is_typing_type_checking(db, model, guard))
        {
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

/// the submodules of `package`, written in `file`, that `from package import *` imports: the
/// names of those that have one, and the files of those that do not
///
/// python imports each name the package's `__all__` gives that is not yet an attribute of
/// it, and where it has no `__all__` it imports nothing beyond what the package imported
/// itself. every name is counted, as if none were an attribute yet, and where something
/// gives `__all__` names that cannot be read off the source every submodule of the package
/// is
///
/// ```python
/// # pkg/__init__.py
/// __all__ = ["b"]
///
/// # pkg/a.py
/// from pkg import *  # imports `pkg.b`
/// ```
///
/// the names are strings, so one `import` cannot spell is a submodule as well: with
/// `__all__ = ["0001_b"]` the same statement imports `pkg/0001_b.py`
fn starred_submodules(
    db: &dyn Db,
    modules: &HashMap<File, Option<ModuleName>>,
    file: File,
    package: &ModuleName,
) -> (Vec<ModuleName>, Vec<File>) {
    let parsed = parsed_module(db, db.program_file(file).python_file(db)).load(db);
    let mut all = DunderAll::default();
    all.visit_body(parsed.suite());
    let directory = file.path(db).as_system_path().and_then(SystemPath::parent);
    let mut unnamed: Vec<File> = modules
        .iter()
        .filter(|(_, name)| name.is_none())
        .filter_map(|(file, _)| {
            let path = file.path(db).as_system_path()?;
            let starred = path.parent() == directory
                && (all.unread
                    || all
                        .names
                        .iter()
                        .any(|name| path.file_stem() == Some(name.as_str())));
            starred.then_some(*file)
        })
        .collect();
    unnamed.sort_by(|a, b| a.path(db).as_str().cmp(b.path(db).as_str()));
    if all.unread {
        let named = modules
            .values()
            .flatten()
            .filter(|name| name.parent().as_ref() == Some(package))
            .cloned()
            .collect();
        return (named, unnamed);
    }
    let named = all
        .names
        .iter()
        .filter_map(|name| ModuleName::new(name))
        .map(|name| {
            let mut submodule = package.clone();
            submodule.extend(&name);
            submodule
        })
        .collect();
    (named, unnamed)
}

/// the names a module gives its `__all__`, wherever it gives them
///
/// a literal list, tuple or string assigned to it, added to it with `+=`, or handed to its
/// `extend`, `append` or `insert` is read. a method that only takes names away is passed
/// over, since a name counted that python then dropped only adds a module to the graph.
/// anything else that binds the name or reaches the list could give it names, and leaves it
/// unread
#[derive(Default)]
struct DunderAll {
    names: Vec<String>,
    unread: bool,
}

impl DunderAll {
    const NAME: &'static str = "__all__";

    fn is_all(expr: &Expr) -> bool {
        matches!(expr, Expr::Name(name) if name.id.as_str() == Self::NAME)
    }

    /// take the names a literal list or tuple gives, or mark the list unread where it is
    /// not one
    fn take(&mut self, value: &Expr) {
        let entries = match value {
            Expr::List(list) => &list.elts,
            Expr::Tuple(tuple) => &tuple.elts,
            _ => {
                self.unread = true;
                return;
            }
        };
        for entry in entries {
            self.take_one(entry);
        }
    }

    /// take the one name a literal string gives
    fn take_one(&mut self, value: &Expr) {
        match value {
            Expr::StringLiteral(literal) => self.names.push(literal.value.to_string()),
            _ => self.unread = true,
        }
    }
}

impl<'a> Visitor<'a> for DunderAll {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        match stmt {
            Stmt::Assign(node) if node.targets.iter().any(Self::is_all) => {
                if node.targets.len() == 1 {
                    self.take(&node.value);
                } else {
                    self.unread = true;
                }
                self.visit_expr(&node.value);
            }
            Stmt::AnnAssign(node) if Self::is_all(&node.target) => {
                if let Some(value) = &node.value {
                    self.take(value);
                    self.visit_expr(value);
                }
            }
            Stmt::AugAssign(node) if Self::is_all(&node.target) => {
                if node.op == ast::Operator::Add {
                    self.take(&node.value);
                } else {
                    self.unread = true;
                }
                self.visit_expr(&node.value);
            }
            Stmt::Import(ast::StmtImport { names, .. })
            | Stmt::ImportFrom(ast::StmtImportFrom { names, .. })
                if names.iter().any(|alias| {
                    alias.asname.as_ref().unwrap_or(&alias.name).as_str() == Self::NAME
                }) =>
            {
                self.unread = true;
            }
            _ => visitor::walk_stmt(self, stmt),
        }
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        if let Expr::Call(call) = expr
            && let Expr::Attribute(attribute) = call.func.as_ref()
            && Self::is_all(&attribute.value)
        {
            match attribute.attr.as_str() {
                "extend" => match call.arguments.args.as_ref() {
                    [value] if call.arguments.keywords.is_empty() => self.take(value),
                    _ => self.unread = true,
                },
                "append" => match call.arguments.args.as_ref() {
                    [value] if call.arguments.keywords.is_empty() => self.take_one(value),
                    _ => self.unread = true,
                },
                "insert" => match call.arguments.args.as_ref() {
                    [_, value] if call.arguments.keywords.is_empty() => self.take_one(value),
                    _ => self.unread = true,
                },
                "remove" | "pop" | "clear" | "sort" | "reverse" | "index" | "count" | "copy" => {}
                _ => self.unread = true,
            }
            for argument in &call.arguments.args {
                self.visit_expr(argument);
            }
            for keyword in &call.arguments.keywords {
                self.visit_expr(&keyword.value);
            }
            return;
        }
        if Self::is_all(expr) {
            self.unread = true;
            return;
        }
        visitor::walk_expr(self, expr);
    }
}

/// whether `test` is `typing`'s `TYPE_CHECKING`, through whatever import or alias, and nothing
/// else the module binds under the name it is read through
///
/// the checker reads a body under any test spelled `TYPE_CHECKING` as one python never runs,
/// and a module can make one true:
///
/// ```python
/// TYPE_CHECKING = True
/// if TYPE_CHECKING:
///     import b  # python imports `b`
/// ```
///
/// so every binding of the name in the scope it is read from has to be the one `typing` writes,
/// whether or not it reaches the test, and an attribute has to be that same member
fn is_typing_type_checking(db: &dyn Db, model: &SemanticModel<'_>, test: &Expr) -> bool {
    let definitions = match test {
        Expr::Name(name) => ty_python_semantic::definitions_for_name(
            model,
            name.id.as_str(),
            name.into(),
            ImportAliasResolution::ResolveAliases,
        ),
        Expr::Attribute(attribute) => {
            ty_python_semantic::definitions_for_attribute(model, attribute)
        }
        _ => return false,
    };
    !definitions.is_empty()
        && definitions.iter().all(|definition| {
            let ResolvedDefinition::Definition(definition) = definition else {
                return false;
            };
            // `typing_extensions` writes it as a re-export of `typing`'s, which an attribute
            // read through that module stops at
            let in_typing = matches!(
                ty_module_resolver::file_to_module(
                    db,
                    definition.program_file(db).resolver_file(db),
                )
                .and_then(|module| module.known(db)),
                Some(KnownModule::Typing | KnownModule::TypingExtensions)
            );
            let range =
                definition.focus_range(db, &parsed_module(db, definition.python_file(db)).load(db));
            in_typing && &source_text(db, range.file())[range.range()] == "TYPE_CHECKING"
        })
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
/// import with the test of every `if` or `elif` whose body it stands in
#[derive(Default)]
struct Statements<'a> {
    classes: Vec<&'a ast::StmtClassDef>,
    imports: Vec<(Import<'a>, Vec<&'a Expr>)>,
    guards: Vec<&'a Expr>,
}

impl<'a> Visitor<'a> for Statements<'a> {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        match stmt {
            Stmt::ClassDef(class) => self.classes.push(class),
            Stmt::Import(node) => self
                .imports
                .push((Import::Plain(node), self.guards.clone())),
            Stmt::ImportFrom(node) => self.imports.push((Import::From(node), self.guards.clone())),
            Stmt::If(node) => {
                self.guards.push(&node.test);
                self.visit_body(&node.body);
                self.guards.pop();
                for clause in &node.elif_else_clauses {
                    if let Some(test) = &clause.test {
                        self.guards.push(test);
                        self.visit_body(&clause.body);
                        self.guards.pop();
                    } else {
                        self.visit_body(&clause.body);
                    }
                }
                return;
            }
            _ => {}
        }
        visitor::walk_stmt(self, stmt);
    }
}

/// whether `base`, a base the `class` statement of the module `model` reads writes as a name
/// or a dotted name, is the class the `class` statement named by `written` makes wherever
/// python runs
///
/// the checker answers with the class a name holds where it type checks, and a module can
/// bind the name to something else where python runs: one taking the accelerated version
/// of its own class binds it twice, the second time under a test the checker never passes
///
/// ```python
/// class Base: ...
///
/// if not TYPE_CHECKING:
///     from _accelerated import Base  # a static type, where python runs
/// ```
///
/// so every name the base is read through, in this module and in each module it is imported
/// from, has to be bound by one statement and nothing else, reachable or not: the `class`
/// statement itself at the end, and a `from` import of it on every step there. a module
/// imported by its dotted name is read the same way, through the import binding its first
/// part
pub(crate) fn names_only_its_class_statement(
    db: &dyn Db,
    model: &SemanticModel<'_>,
    base: &Expr,
    written: (File, TextRange),
) -> bool {
    let mut parts = Vec::new();
    let mut current = base;
    loop {
        match current {
            Expr::Name(name) => {
                parts.push(name.id.as_str());
                break;
            }
            Expr::Attribute(attribute) => {
                parts.push(attribute.attr.as_str());
                current = &attribute.value;
            }
            _ => return false,
        }
    }
    parts.reverse();
    let Some((last, path)) = parts.split_last() else {
        return false;
    };
    let environment = model.program_file().resolver_environment(db);
    let mut file = model.file();
    if let Some((first, rest)) = path.split_first() {
        let parsed = parsed_module(db, db.program_file(file).python_file(db)).load(db);
        let Some(mut module) = module_bound_to(db, environment, file, parsed.suite(), first) else {
            return false;
        };
        for part in rest {
            let Some(part) = ModuleName::new(part) else {
                return false;
            };
            module.extend(&part);
        }
        let Some(found) = source_file(db, environment, file, &module) else {
            return false;
        };
        file = found;
    }
    class_bound_to(db, environment, file, last, written)
}

/// the python source file `module` resolves to from `file`, where it resolves to one
fn source_file(
    db: &dyn Db,
    environment: ResolverEnvironment<'_>,
    file: File,
    module: &ModuleName,
) -> Option<File> {
    ty_module_resolver::resolve_module(db, ImportingFile::File(file, environment), module)
        .and_then(|module| module.file(db))
        .filter(|found| !found.is_stub(db))
}

/// whether `name` in the module `file` is bound by one statement, which is the `class`
/// statement `written` names or a `from` import of a name that is, through other modules
fn class_bound_to(
    db: &dyn Db,
    environment: ResolverEnvironment<'_>,
    mut file: File,
    name: &str,
    written: (File, TextRange),
) -> bool {
    let mut name = name.to_string();
    // bounded the way the base walks are: an import chain that comes back to a name it has
    // read is a cycle, and python would fail to import it
    for _ in 0..64 {
        let parsed = parsed_module(db, db.program_file(file).python_file(db)).load(db);
        let Some(binding) = sole_binding(parsed.suite(), &name) else {
            return false;
        };
        match binding {
            Binding::Class(range) => return (file, range) == written,
            Binding::From(node, original) => {
                let Ok(module) = ModuleName::from_import_statement(
                    db,
                    ImportingFile::File(file, environment),
                    node,
                ) else {
                    return false;
                };
                let Some(found) = source_file(db, environment, file, &module) else {
                    return false;
                };
                file = found;
                name = original;
            }
            Binding::Module(_) | Binding::Other => return false,
        }
    }
    false
}

/// the module the name `name` of the module `file` is bound to, where one statement binds it
/// and that statement imports a module under it
fn module_bound_to(
    db: &dyn Db,
    environment: ResolverEnvironment<'_>,
    file: File,
    suite: &[Stmt],
    name: &str,
) -> Option<ModuleName> {
    match sole_binding(suite, name)? {
        Binding::Module(module) => Some(module),
        Binding::From(node, original) => {
            let mut module =
                ModuleName::from_import_statement(db, ImportingFile::File(file, environment), node)
                    .ok()?;
            module.extend(&ModuleName::new(&original)?);
            source_file(db, environment, file, &module).map(|_| module)
        }
        Binding::Class(_) | Binding::Other => None,
    }
}

/// what binds a name at module level
enum Binding<'a> {
    /// a `class` statement, by the range of its name
    Class(TextRange),
    /// `from module import original as name`
    From(&'a ast::StmtImportFrom, String),
    /// `import module`, or `import module as name`
    Module(ModuleName),
    /// anything else
    Other,
}

/// the one statement that binds `name` in the module `suite` is the body of, wherever it
/// stands and whether or not python reaches it, or `None` where none does, more than one
/// does, or one could without saying so: a star import, or a `global` in a nested scope
fn sole_binding<'a>(suite: &'a [Stmt], name: &str) -> Option<Binding<'a>> {
    let mut bindings = Bindings {
        name,
        found: Vec::new(),
        unread: false,
        depth: 0,
    };
    bindings.visit_body(suite);
    if bindings.unread || bindings.found.len() != 1 {
        return None;
    }
    bindings.found.pop()
}

struct Bindings<'a, 'n> {
    name: &'n str,
    found: Vec<Binding<'a>>,
    unread: bool,
    /// how many function or class scopes deep the walk is, where only a `global` binds
    depth: usize,
}

impl<'a> Bindings<'a, '_> {
    fn target(&mut self, target: &'a Expr) {
        match target {
            Expr::Name(name) if name.id.as_str() == self.name => self.found.push(Binding::Other),
            Expr::Tuple(tuple) => tuple.iter().for_each(|element| self.target(element)),
            Expr::List(list) => list.iter().for_each(|element| self.target(element)),
            Expr::Starred(starred) => self.target(&starred.value),
            _ => {}
        }
    }
}

impl<'a> Visitor<'a> for Bindings<'a, '_> {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        if self.depth > 0 {
            if let Stmt::Global(global) = stmt
                && global.names.iter().any(|name| name.as_str() == self.name)
            {
                self.unread = true;
            }
            visitor::walk_stmt(self, stmt);
            return;
        }
        match stmt {
            Stmt::ClassDef(class) => {
                if class.name.as_str() == self.name {
                    self.found.push(Binding::Class(class.name.range()));
                }
                for decorator in &class.decorator_list {
                    self.visit_expr(&decorator.expression);
                }
                if let Some(arguments) = &class.arguments {
                    self.visit_arguments(arguments);
                }
                self.depth += 1;
                self.visit_body(&class.body);
                self.depth -= 1;
                return;
            }
            Stmt::FunctionDef(function) => {
                if function.name.as_str() == self.name {
                    self.found.push(Binding::Other);
                }
                self.depth += 1;
                self.visit_body(&function.body);
                self.depth -= 1;
                return;
            }
            Stmt::Import(node) => {
                for alias in &node.names {
                    let bound = alias.asname.as_ref().map_or_else(
                        || alias.name.as_str().split('.').next().unwrap_or_default(),
                        |asname| asname.as_str(),
                    );
                    if bound != self.name {
                        continue;
                    }
                    let module = if alias.asname.is_some() {
                        ModuleName::new(alias.name.as_str())
                    } else {
                        ModuleName::new(bound)
                    };
                    self.found
                        .push(module.map_or(Binding::Other, Binding::Module));
                }
            }
            Stmt::ImportFrom(node) => {
                for alias in &node.names {
                    if alias.name.as_str() == "*" {
                        self.unread = true;
                    } else if alias.asname.as_ref().unwrap_or(&alias.name).as_str() == self.name {
                        self.found.push(Binding::From(node, alias.name.to_string()));
                    }
                }
            }
            Stmt::Assign(node) => node.targets.iter().for_each(|target| self.target(target)),
            Stmt::AnnAssign(node) if node.value.is_some() => self.target(&node.target),
            Stmt::AugAssign(node) => self.target(&node.target),
            Stmt::For(node) => self.target(&node.target),
            Stmt::With(node) => {
                for item in &node.items {
                    if let Some(target) = &item.optional_vars {
                        self.target(target);
                    }
                }
            }
            Stmt::Delete(node) => node.targets.iter().for_each(|target| self.target(target)),
            Stmt::TypeAlias(node) => self.target(&node.name),
            Stmt::Try(node) => {
                for handler in &node.handlers {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    if handler
                        .name
                        .as_ref()
                        .is_some_and(|name| name.as_str() == self.name)
                    {
                        self.found.push(Binding::Other);
                    }
                }
            }
            _ => {}
        }
        visitor::walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        if self.depth > 0 {
            visitor::walk_expr(self, expr);
            return;
        }
        if let Expr::Named(named) = expr {
            self.target(&named.target);
        }
        if let Expr::Lambda(_) = expr {
            return;
        }
        visitor::walk_expr(self, expr);
    }

    fn visit_pattern(&mut self, pattern: &'a ast::Pattern) {
        if self.depth > 0 {
            visitor::walk_pattern(self, pattern);
            return;
        }
        let captured = match pattern {
            ast::Pattern::MatchAs(node) => node.name.as_ref(),
            ast::Pattern::MatchStar(node) => node.name.as_ref(),
            ast::Pattern::MatchMapping(node) => node.find_rest(),
            _ => None,
        };
        if captured.is_some_and(|name| name.as_str() == self.name) {
            self.found.push(Binding::Other);
        }
        visitor::walk_pattern(self, pattern);
    }
}
