//! basedpython: the `__all__` the lowering writes for a module that does not bind one itself
//!
//! a basedpython module exports every module-level name it binds itself, so `from m import *`
//! binds them and nothing the module only imported. [`generated_dunder_all`] decides which
//! names those are and which of them the module has bound once it has run, read off the
//! module's syntax alone, so that ty's view of a star import (`re_exports`) and
//! the list the lowering writes are one answer
//!
//! a static `__all__` must never list a name the module has not bound, on any platform or
//! python version it runs on: `from m import *` raises `AttributeError` for one. which branch
//! of an `if sys.platform == ...` runs, or whether a `try` completes, is not something a
//! checker running on one platform can promise, so the answer is structural: a name is
//! [`GeneratedName::always_bound`] when a statement of the module body itself binds it, in a
//! way it always does once that statement completes, and no statement of the module may
//! delete it. every other name is listed only once the running module is found to have bound
//! it

use ruff_db::parsed::parsed_module;
use ruff_db::source::source_text;
use ruff_python_ast::helpers::{
    binding_keyword, is_sentinel_declaration, is_type_def, last_bound_parameter,
    parameter_modifiers, trailing_block_assignments, trailing_block_definitely_assigns,
    trailing_block_may_end_deleted,
};
use ruff_python_ast::name::Name;
use ruff_python_ast::visitor::{
    Visitor, walk_comprehension, walk_expr, walk_parameters, walk_pattern, walk_stmt,
};
use ruff_python_ast::{self as ast, Expr, Stmt};
use ruff_text_size::TextRange;
use rustc_hash::{FxHashMap, FxHashSet};

use ty_module_resolver::{ImportingFile, ModuleName, resolve_module, resolve_real_module};

use crate::{Db, ProgramFile};

/// basedpython: the `__all__` the lowering writes for a module that does not bind `__all__`
/// itself, as [`generated_dunder_all`] answers it
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub struct GeneratedDunderAll {
    /// every module-level name the module binds itself, other than a `private` one or one
    /// starting with `_`, each once, in the order the module first binds it. a name the
    /// module only imports is not one, but one it re-exports (`from x export y`, or the
    /// python spelling `from x import y as y`) is
    pub names: Box<[GeneratedName]>,
    /// each `from x export *`, in source order, whose star import binds the names it
    /// re-exports
    pub star_exports: Box<[StarExport]>,
}

/// a name the generated `__all__` lists
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub struct GeneratedName {
    pub name: Name,
    /// whether the module has bound the name once it has run, whatever platform or python
    /// version it runs on and whichever way its conditions go: a statement of the module
    /// body itself, outside any `if`, `try`, loop, `with` or `match`, binds it as a target
    /// it always binds once the statement completes, and no statement of the module, nor of
    /// a function or class that declares the name `global`, deletes it
    ///
    /// a walrus never makes a name always bound, since the expression around it may not
    /// evaluate it, and neither does an `except ... as name`, which python deletes again
    /// at the end of its handler, nor a binding in a function or class that declares the
    /// name `global`, which binds it only once it runs. a trailing lambda block writes a
    /// name an enclosing scope binds through to that scope, so one that deletes such a name
    /// may delete the module's
    pub always_bound: bool,
    /// whether the module only declares the name, with a bare annotation (`x: int`), and
    /// never binds it. a stub's reader takes that declaration for the definition, so a stub
    /// exports the name, but a module that runs never has it
    pub declared_only: bool,
}

/// a `from x export *`
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub struct StarExport {
    /// the module the star import is from, as written: `None` for `from . export *`
    pub module: Option<Name>,
    /// how many leading dots the module is written with
    pub level: u32,
    /// the statement's range
    #[get_size(ignore)]
    pub range: TextRange,
}

/// basedpython: the `__all__` the lowering writes for `file`, `None` for a file that is not
/// basedpython, or a module that binds `__all__` itself. a module binds it itself when a
/// module-level statement binds it, or a function or class that declares it `global` does:
/// that `__all__` is the module's export list, and nothing is generated
#[salsa::tracked(returns(as_ref), heap_size=ruff_memory_usage::heap_size)]
pub fn generated_dunder_all(db: &dyn Db, file: ProgramFile<'_>) -> Option<GeneratedDunderAll> {
    let source_file = file.file(db);
    if !source_file.source_type(db).is_basedpython() {
        return None;
    }
    let _span = tracing::trace_span!("generated_dunder_all", file=?source_file.path(db)).entered();

    let module = parsed_module(db, file.python_file(db)).load(db);
    let source = source_text(db, source_file);
    let mut bindings = ModuleBindings::new(
        module.suite(),
        source.as_str(),
        db.block_scoped_declarations(source_file),
    );
    bindings.visit_body(module.suite());
    bindings.finish()
}

/// whether the module `suite` binds `__all__` itself, which [`generated_dunder_all`] then
/// generates none for. read from the syntax alone, so it answers for python as well
pub fn binds_dunder_all(suite: &[Stmt], source: &str) -> bool {
    let mut bindings = ModuleBindings::new(suite, source, false);
    bindings.visit_body(suite);
    bindings.binds_dunder_all
}

/// basedpython: every name the `__all__` the lowering generates for `file` lists, as a star
/// import of the module binds them: each name the module binds itself, and each one a
/// `from x export *` re-exports. `None` for a module that gets no generated `__all__` (see
/// [`generated_dunder_all`])
pub fn generated_dunder_all_names<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
) -> Option<&'db [Name]> {
    generated_dunder_all(db, file)?;
    Some(crate::re_exports::exported_names(db, file))
}

/// basedpython: the module `star`, a `from x export *` of `file`, imports, and the names its
/// star import binds: those `x` exports. `None` for a module that can't be resolved
pub fn star_export_target<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    star: &StarExport,
) -> Option<StarExportTarget<'db>> {
    let importing = ImportingFile::File(file.file(db), file.resolver_environment(db));
    let module_name = ModuleName::from_identifier_parts(
        db,
        importing,
        star.module.as_ref().map(Name::as_str),
        star.level,
    )
    .ok()?;
    let exporter = resolve_module(db, importing, &module_name)?.file(db)?;
    // a stub says nothing of what the module it describes runs as, so that is read off the
    // module itself
    let lowered_names = resolve_real_module(db, importing, &module_name)
        .and_then(|module| module.file(db))
        .filter(|runs| runs.source_type(db).is_basedpython() && !runs.is_stub(db))
        .map(|runs| {
            crate::re_exports::exported_names(db, ProgramFile::new(db, runs, file.program(db)))
        });
    Some(StarExportTarget {
        names: crate::re_exports::exported_names(
            db,
            ProgramFile::new(db, exporter, file.program(db)),
        ),
        lowered_names,
    })
}

/// the module a `from x export *` imports, as [`star_export_target`] resolves it
pub struct StarExportTarget<'db> {
    /// the names the checker reads a star import of the module as binding, which a stub
    /// describing the module decides
    pub names: &'db [Name],
    /// the names a star import of the module binds as it runs, when the module that runs is a
    /// basedpython source: it runs as its lowering, whose namespace holds names the lowering
    /// binds alongside the ones it exports. `None` for any other module, whose namespace holds
    /// only its own
    pub lowered_names: Option<&'db [Name]>,
}

/// how a statement binds a name
#[derive(Clone, Copy, PartialEq, Eq)]
enum Binding {
    /// the module binds the name itself: a definition, an assignment, or a re-exporting
    /// import. `unconditional` when the statement always binds it once it completes
    Own { unconditional: bool },
    /// a bare annotation, `x: int`, which declares the name without binding it
    Declaration,
    /// an import that does not re-export the name
    Import,
}

/// what [`ModuleBindings`] knows of one module-level name
#[derive(Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is one independent fact the walk learns about the name"
)]
struct NameFacts {
    /// the module binds it itself somewhere
    own: bool,
    /// the module declares it with a bare annotation somewhere
    declared: bool,
    /// a statement of the module body itself always binds it once it completes
    top_level: bool,
    /// the module imports it, without re-exporting it
    imported: bool,
    /// the module may delete it
    deleted: bool,
    /// a module-level declaration of it is `private`, which the lowering renames
    private: bool,
}

/// collects [`generated_dunder_all`] from the module's statements, and from the bodies of its
/// functions and classes what they do to a name they declare `global`
struct ModuleBindings<'a> {
    /// the statements of the module body
    module: &'a [Stmt],
    source: &'a str,
    /// whether a `let` or `var` written in a block is in scope only within the block (see
    /// [`crate::Db::block_scoped_declarations`])
    block_scoped: bool,
    /// each name the module binds or declares itself, in the order it first does
    order: Vec<&'a Name>,
    facts: FxHashMap<&'a Name, NameFacts>,
    /// each name a trailing lambda block of the module body writes, which writes the module's
    /// own name once the module binds it at all
    block_writes: Vec<&'a Name>,
    /// each name a plain `import a` or `import a.b` binds, as an import
    imported_packages: FxHashSet<&'a str>,
    /// how many compound statements of the module body the walk is inside
    nesting: u32,
    binds_dunder_all: bool,
    star_exports: Vec<StarExport>,
}

impl<'a> ModuleBindings<'a> {
    fn new(module: &'a [Stmt], source: &'a str, block_scoped: bool) -> Self {
        Self {
            module,
            source,
            block_scoped,
            order: Vec::new(),
            facts: FxHashMap::default(),
            block_writes: Vec::new(),
            imported_packages: FxHashSet::default(),
            nesting: 0,
            binds_dunder_all: false,
            star_exports: Vec::new(),
        }
    }

    fn bind(&mut self, name: &'a Name, binding: Binding) {
        // a bare annotation declares `__all__` without binding it, so the module still has
        // none of its own
        if name == "__all__" && binding != Binding::Declaration {
            self.binds_dunder_all = true;
        }
        let facts = self.facts.entry(name).or_default();
        if !facts.own && !facts.declared && binding != Binding::Import {
            self.order.push(name);
        }
        match binding {
            Binding::Own { unconditional } => {
                facts.own = true;
                if unconditional && self.nesting == 0 {
                    facts.top_level = true;
                }
            }
            Binding::Declaration => facts.declared = true,
            Binding::Import => facts.imported = true,
        }
    }

    fn delete(&mut self, name: &'a Name) {
        self.facts.entry(name).or_default().deleted = true;
    }

    fn mark_private(&mut self, name: &'a Name) {
        self.facts.entry(name).or_default().private = true;
    }

    /// visits `stmt` as one nested in a compound statement of the module body
    fn visit_nested(&mut self, stmt: &'a Stmt) {
        self.nesting += 1;
        walk_stmt(self, stmt);
        self.nesting -= 1;
    }

    /// what a function or class body does to the module's names it declares `global`
    fn visit_scope(&mut self, body: &'a [Stmt]) {
        let mut scope = ScopeBindings::default();
        scope.visit_body(body);
        let is_dunder_all = |name: &&Name| name.as_str() == "__all__";
        if scope.globals.iter().any(is_dunder_all) && scope.bound.iter().any(is_dunder_all) {
            self.binds_dunder_all = true;
        }
        for name in scope.deleted {
            if scope.globals.contains(&name) {
                self.delete(name);
            }
        }
        // the scope binds the module's name, once it runs
        for name in scope
            .globals
            .iter()
            .copied()
            .filter(|name| scope.bound.contains(name))
        {
            self.bind(
                name,
                Binding::Own {
                    unconditional: false,
                },
            );
        }
        for name in scope.block_deletes {
            self.delete(name);
        }
        for nested in scope.nested {
            self.visit_scope(nested);
        }
    }

    /// what a trailing lambda block of the module body does to the module's names. the
    /// lowering writes each name the block assigns that the module binds through to the
    /// module's, with a `global`, and a block that runs exactly once, a `once` one, keeps a
    /// name it assigns on every path through it even when the module binds it nowhere else
    fn visit_trailing_block(&mut self, block: &'a ast::StmtFunctionDef) {
        let once = self.is_once(block);
        for assigned in trailing_block_assignments(&block.body) {
            let name = &assigned.id;
            if trailing_block_may_end_deleted(&block.body, name, once) {
                self.delete(name);
            }
            self.block_writes.push(name);
            if once && trailing_block_definitely_assigns(&block.body, name) {
                self.bind(
                    name,
                    Binding::Own {
                        unconditional: false,
                    },
                );
            }
        }
        self.visit_scope(&block.body);
    }

    /// whether `block` is passed to a callable that calls it exactly once: one the module body
    /// defines with a `def`, whose block parameter is `once`
    fn is_once(&self, block: &ast::StmtFunctionDef) -> bool {
        let Some(Expr::Name(callee)) = block.trailing_lambda_callee() else {
            return false;
        };
        self.module
            .iter()
            .find_map(|stmt| match stmt {
                Stmt::FunctionDef(def) if def.name.id == callee.id => Some(def),
                _ => None,
            })
            .and_then(|def| last_bound_parameter(&def.parameters))
            .is_some_and(|parameter| parameter_modifiers(self.source, parameter).once)
    }

    fn finish(mut self) -> Option<GeneratedDunderAll> {
        if self.binds_dunder_all {
            return None;
        }
        for name in std::mem::take(&mut self.block_writes) {
            let imported = self.imported_packages.contains(name.as_str());
            let facts = self.facts.entry(name).or_default();
            if (imported || facts.imported || facts.declared) && !facts.own {
                if !facts.declared {
                    self.order.push(name);
                }
                facts.own = true;
            }
        }
        let names = self
            .order
            .into_iter()
            .filter_map(|name| {
                let facts = &self.facts[name];
                (!facts.private && !name.starts_with('_')).then(|| GeneratedName {
                    name: name.clone(),
                    always_bound: facts.top_level && !facts.deleted,
                    declared_only: !facts.own,
                })
            })
            .collect();
        Some(GeneratedDunderAll {
            names,
            star_exports: self.star_exports.into_boxed_slice(),
        })
    }
}

impl<'a> Visitor<'a> for ModuleBindings<'a> {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        match stmt {
            Stmt::FunctionDef(function) => {
                for decorator in &function.decorator_list {
                    self.visit_decorator(decorator);
                }
                self.visit_parameters(&function.parameters);
                if let Some(returns) = &function.returns {
                    self.visit_expr(returns);
                }
                if let Some(raises) = &function.raises {
                    self.visit_expr(raises);
                }
                if function.is_trailing_lambda {
                    self.visit_trailing_block(function);
                    return;
                }
                // an anonymous `def` binds no name, and a `type def` is erased
                if !function.is_anonymous && !is_type_def(function) {
                    if has_private_modifier(&function.decorator_list) {
                        self.mark_private(&function.name.id);
                    }
                    self.bind(
                        &function.name.id,
                        Binding::Own {
                            unconditional: true,
                        },
                    );
                }
                self.visit_scope(&function.body);
            }
            Stmt::ClassDef(class) => {
                for decorator in &class.decorator_list {
                    self.visit_decorator(decorator);
                }
                if let Some(arguments) = &class.arguments {
                    self.visit_arguments(arguments);
                }
                // an extension names the type it extends, and binds nothing
                if !class.is_extension() {
                    if has_private_modifier(&class.decorator_list) {
                        self.mark_private(&class.name.id);
                    }
                    self.bind(
                        &class.name.id,
                        Binding::Own {
                            unconditional: true,
                        },
                    );
                }
                self.visit_scope(&class.body);
            }
            Stmt::AnnAssign(assign) => {
                if let Some(value) = &assign.value {
                    self.visit_expr(value);
                }
                self.visit_expr(&assign.annotation);
                if let Expr::Name(name) = assign.target.as_ref() {
                    // a `let` or `var` written in a block is in scope only within it, so it is
                    // no name of the module's
                    if self.nesting > 0
                        && self.block_scoped
                        && binding_keyword(assign, self.source).is_some()
                    {
                        return;
                    }
                    if ruff_python_ast::helpers::declaration_marker_visibility(&assign.annotation)
                        == ruff_python_ast::helpers::MemberVisibility::Private
                    {
                        self.mark_private(&name.id);
                    }
                    // `sentinel NAME` has no value written, and binds `NAME` to the sentinel
                    let binding = if assign.value.is_some() || is_sentinel_declaration(assign) {
                        Binding::Own {
                            unconditional: true,
                        }
                    } else {
                        Binding::Declaration
                    };
                    self.bind(&name.id, binding);
                } else {
                    self.visit_expr(&assign.target);
                }
            }
            Stmt::TypeAlias(alias) => {
                if let Expr::Name(name) = alias.name.as_ref() {
                    if alias.is_private {
                        self.mark_private(&name.id);
                    }
                    self.bind(
                        &name.id,
                        Binding::Own {
                            unconditional: true,
                        },
                    );
                }
            }
            Stmt::Import(import) => {
                for alias in &import.names {
                    match &alias.asname {
                        // `import x as x` is python's spelling of a re-export
                        Some(asname) if asname.id == alias.name.id => {
                            self.bind(
                                &asname.id,
                                Binding::Own {
                                    unconditional: true,
                                },
                            );
                        }
                        Some(asname) => self.bind(&asname.id, Binding::Import),
                        // `import a.b` binds `a`, as an import and nothing else
                        None => {
                            let package = alias.name.id.split('.').next().unwrap_or_default();
                            if package == "__all__" {
                                self.binds_dunder_all = true;
                            }
                            self.imported_packages.insert(package);
                        }
                    }
                }
            }
            Stmt::ImportFrom(import) => {
                for alias in &import.names {
                    if alias.name.id == "*" {
                        if import.is_export {
                            self.star_exports.push(StarExport {
                                module: import.module.as_ref().map(|module| module.id.clone()),
                                level: import.level,
                                range: import.range,
                            });
                        }
                        continue;
                    }
                    let name = alias.asname.as_ref().unwrap_or(&alias.name);
                    // `from x import y as y` is python's spelling of `from x export y`
                    let reexported = import.is_export
                        || alias
                            .asname
                            .as_ref()
                            .is_some_and(|asname| asname.id == alias.name.id);
                    let binding = if reexported {
                        Binding::Own {
                            unconditional: true,
                        }
                    } else {
                        Binding::Import
                    };
                    self.bind(&name.id, binding);
                }
            }
            Stmt::Try(ast::StmtTry {
                body,
                handlers,
                orelse,
                finalbody,
                ..
            }) => {
                self.nesting += 1;
                self.visit_body(body);
                for handler in handlers {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    if let Some(type_) = &handler.type_ {
                        self.visit_expr(type_);
                    }
                    // python deletes the name again at the end of the handler
                    if let Some(name) = &handler.name {
                        self.delete(&name.id);
                    }
                    self.visit_body(&handler.body);
                }
                self.visit_body(orelse);
                self.visit_body(finalbody);
                self.nesting -= 1;
            }
            // a `let` without an `else` must match, so once it completes it has bound every
            // name of its pattern
            Stmt::Let(ast::StmtLet { orelse, .. }) if orelse.is_empty() => walk_stmt(self, stmt),
            Stmt::If(_)
            | Stmt::While(_)
            | Stmt::For(_)
            | Stmt::With(_)
            | Stmt::Match(_)
            | Stmt::Let(_) => self.visit_nested(stmt),
            Stmt::Assign(_)
            | Stmt::AugAssign(_)
            | Stmt::Delete(_)
            | Stmt::Expr(_)
            | Stmt::Assert(_)
            | Stmt::Raise(_)
            | Stmt::Return(_)
            | Stmt::Break(_) => walk_stmt(self, stmt),
            Stmt::Global(_)
            | Stmt::Nonlocal(_)
            | Stmt::Continue(_)
            | Stmt::Pass(_)
            | Stmt::IpyEscapeCommand(_) => {}
        }
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        match expr {
            Expr::Name(name) => match name.ctx {
                ast::ExprContext::Store => {
                    self.bind(
                        &name.id,
                        Binding::Own {
                            unconditional: true,
                        },
                    );
                }
                ast::ExprContext::Del => self.delete(&name.id),
                ast::ExprContext::Load | ast::ExprContext::Invalid => {}
            },
            Expr::Named(named) => {
                self.visit_expr(&named.value);
                // a field of an anonymous named tuple, `(count: int)`, is written as one
                // too, with a target that binds nothing
                if let Expr::Name(name) = named.target.as_ref()
                    && name.ctx == ast::ExprContext::Store
                {
                    self.bind(
                        &name.id,
                        Binding::Own {
                            unconditional: false,
                        },
                    );
                }
            }
            // a lambda's parameters and body are its own, though its defaults are evaluated
            // where it is written
            Expr::Lambda(lambda) => {
                if let Some(parameters) = &lambda.parameters {
                    for default in parameters
                        .iter_non_variadic_params()
                        .filter_map(|parameter| parameter.default.as_deref())
                    {
                        self.visit_expr(default);
                    }
                }
            }
            // a comprehension's targets are its own, but a walrus in it binds in the
            // enclosing scope
            Expr::ListComp(_) | Expr::SetComp(_) | Expr::DictComp(_) | Expr::Generator(_) => {
                let mut leaks = ComprehensionWalruses { bound: Vec::new() };
                leaks.visit_expr(expr);
                for name in leaks.bound {
                    self.bind(
                        name,
                        Binding::Own {
                            unconditional: false,
                        },
                    );
                }
            }
            _ => walk_expr(self, expr),
        }
    }

    fn visit_pattern(&mut self, pattern: &'a ast::Pattern) {
        for name in pattern_bindings(pattern) {
            self.bind(
                name,
                Binding::Own {
                    unconditional: true,
                },
            );
        }
    }

    fn visit_parameters(&mut self, parameters: &'a ast::Parameters) {
        // only the defaults and annotations, which are evaluated where the function is
        // defined. the parameters themselves bind in its body
        walk_parameters(self, parameters);
    }

    fn visit_parameter(&mut self, parameter: &'a ast::Parameter) {
        if let Some(annotation) = &parameter.annotation {
            self.visit_expr(annotation);
        }
    }
}

/// the names a function or class body binds, deletes and declares `global`, and the bodies of
/// the functions and classes nested in it
#[derive(Default)]
struct ScopeBindings<'a> {
    /// the names the scope declares `global`, in the order it first does
    globals: Vec<&'a Name>,
    bound: FxHashSet<&'a Name>,
    deleted: Vec<&'a Name>,
    /// each name a trailing lambda block nested in the scope writes back and may leave
    /// deleted. the lowering writes a name a block assigns through to the nearest enclosing
    /// scope that binds it, which may be the module, so the block may delete the module's
    block_deletes: Vec<&'a Name>,
    nested: Vec<&'a [Stmt]>,
}

impl<'a> Visitor<'a> for ScopeBindings<'a> {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        match stmt {
            Stmt::FunctionDef(function) => {
                for decorator in &function.decorator_list {
                    self.visit_decorator(decorator);
                }
                walk_parameters(self, &function.parameters);
                if function.is_trailing_lambda {
                    // whether the block is a `once` one isn't known here, and one that isn't
                    // completes by its `return` too, which is every way a `once` block does
                    self.block_deletes.extend(
                        trailing_block_assignments(&function.body)
                            .into_iter()
                            .map(|assigned| &assigned.id)
                            .filter(|name| {
                                trailing_block_may_end_deleted(&function.body, name, false)
                            }),
                    );
                } else if !function.is_anonymous {
                    self.bound.insert(&function.name.id);
                }
                self.nested.push(&function.body);
            }
            Stmt::ClassDef(class) => {
                for decorator in &class.decorator_list {
                    self.visit_decorator(decorator);
                }
                if let Some(arguments) = &class.arguments {
                    self.visit_arguments(arguments);
                }
                self.bound.insert(&class.name.id);
                self.nested.push(&class.body);
            }
            Stmt::Global(global) => {
                for name in &global.names {
                    if !self.globals.contains(&&name.id) {
                        self.globals.push(&name.id);
                    }
                }
            }
            Stmt::TypeAlias(alias) => {
                if let Expr::Name(name) = alias.name.as_ref() {
                    self.bound.insert(&name.id);
                }
            }
            Stmt::Import(ast::StmtImport { names, .. })
            | Stmt::ImportFrom(ast::StmtImportFrom { names, .. }) => {
                for alias in names {
                    let name = alias.asname.as_ref().unwrap_or(&alias.name);
                    self.bound.insert(&name.id);
                }
            }
            _ => walk_stmt(self, stmt),
        }
    }

    fn visit_except_handler(&mut self, handler: &'a ast::ExceptHandler) {
        let ast::ExceptHandler::ExceptHandler(except) = handler;
        if let Some(name) = &except.name {
            self.bound.insert(&name.id);
            self.deleted.push(&name.id);
        }
        ruff_python_ast::visitor::walk_except_handler(self, handler);
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        match expr {
            Expr::Name(name) => match name.ctx {
                ast::ExprContext::Store => {
                    self.bound.insert(&name.id);
                }
                ast::ExprContext::Del => self.deleted.push(&name.id),
                ast::ExprContext::Load | ast::ExprContext::Invalid => {}
            },
            Expr::Lambda(_) => {}
            Expr::ListComp(_) | Expr::SetComp(_) | Expr::DictComp(_) | Expr::Generator(_) => {
                let mut leaks = ComprehensionWalruses { bound: Vec::new() };
                leaks.visit_expr(expr);
                self.bound.extend(leaks.bound);
            }
            _ => walk_expr(self, expr),
        }
    }

    fn visit_pattern(&mut self, pattern: &'a ast::Pattern) {
        self.bound.extend(pattern_bindings(pattern));
    }
}

/// the walrus targets of a comprehension, which bind in the scope around it, nested
/// comprehensions included
struct ComprehensionWalruses<'a> {
    bound: Vec<&'a Name>,
}

impl<'a> Visitor<'a> for ComprehensionWalruses<'a> {
    fn visit_expr(&mut self, expr: &'a Expr) {
        match expr {
            Expr::Named(named) => {
                if let Expr::Name(name) = named.target.as_ref()
                    && name.ctx == ast::ExprContext::Store
                {
                    self.bound.push(&name.id);
                }
                self.visit_expr(&named.value);
            }
            // a walrus can't leak out of a lambda
            Expr::Lambda(_) => {}
            _ => walk_expr(self, expr),
        }
    }

    fn visit_comprehension(&mut self, comprehension: &'a ast::Comprehension) {
        walk_comprehension(self, comprehension);
    }
}

/// the names `pattern` captures
fn pattern_bindings(pattern: &ast::Pattern) -> Vec<&Name> {
    struct Captures<'a> {
        names: Vec<&'a Name>,
    }
    impl<'a> Visitor<'a> for Captures<'a> {
        fn visit_pattern(&mut self, pattern: &'a ast::Pattern) {
            match pattern {
                ast::Pattern::MatchAs(ast::PatternMatchAs {
                    name: Some(name), ..
                })
                | ast::Pattern::MatchStar(ast::PatternMatchStar {
                    name: Some(name), ..
                }) if name.id != "_" => self.names.push(&name.id),
                ast::Pattern::MatchMapping(mapping) => {
                    self.names
                        .extend(mapping.items.iter().filter_map(|item| match item {
                            ast::MappingPatternItem::Rest(rest) => Some(&rest.id),
                            ast::MappingPatternItem::KeyPatternPair { .. } => None,
                        }));
                }
                _ => {}
            }
            walk_pattern(self, pattern);
        }

        // a value pattern reads its expression, and binds nothing
        fn visit_expr(&mut self, _expr: &'a Expr) {}
    }
    let mut captures = Captures { names: Vec::new() };
    captures.visit_pattern(pattern);
    captures.names
}

/// whether a `def` or `class` carries the synthetic decorator the `private` keyword parses
/// to. a real `@private` decorator is an ordinary name
pub(crate) fn has_private_modifier(decorators: &[ast::Decorator]) -> bool {
    decorators.iter().any(|decorator| {
        matches!(
            &decorator.expression,
            ast::Expr::Name(name)
                if name.ctx == ast::ExprContext::Invalid && name.id.as_str() == "private"
        )
    })
}
