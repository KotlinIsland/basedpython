//! The python a `type def` runs as.
//!
//! The body runs apart from its module, since importing the module would run all of it, and it is
//! the module being checked. What the body reads from the module is given to it instead:
//!
//! - a class, a type alias, a type function, or a module of the project, as the checker reads it
//! - anything else, by running the statements that bind it, with what those read in turn

use std::collections::BTreeMap;
use std::sync::OnceLock;

use ruff_db::parsed::{ParsedModuleRef, parsed_module};
use ruff_db::source::source_text;
use ruff_python_ast::name::Name;
use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{self as ast, PythonVersion};
use ruff_text_size::{Ranged, TextRange, TextSize};
use ty_module_resolver::{ImportingFile, ModuleName, SearchPath, resolve_module_confident};
use ty_python_core::definition::DefinitionKind;
use ty_python_core::scope::{FileScopeId, ScopeId};
use ty_python_core::{SemanticIndex, global_scope, semantic_index};

use crate::place::explicit_global_symbol;
use crate::types::function::{FunctionDecorators, FunctionType};
use crate::types::infer::InferenceFlags;
use crate::types::{ClassLiteral, KnownInstanceType, Type, TypeAliasType};
use crate::{Db, FxIndexMap};

/// Lowers basedpython source to the python of a version.
pub type TypeFunctionLowering = fn(&str, PythonVersion) -> Result<String, String>;

static LOWERING: OnceLock<TypeFunctionLowering> = OnceLock::new();

/// Sets how the body of a type function is lowered to python before it runs.
///
/// The transpiler is a crate above this one, so it hands its entry point down. Where nothing has,
/// a body runs as it is written, which only works for one that is also python.
pub fn set_type_function_lowering(lowering: TypeFunctionLowering) {
    // every caller passes the same function
    let _ = LOWERING.set(lowering);
}

/// What the body of a type function can name without importing it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(super) enum Named<'db> {
    /// A class, whose type arguments have not been given: `list`, not `list[Unknown]`.
    Class(ClassLiteral<'db>),
    Type(Type<'db>),
    /// A type alias, which may take type arguments of its own.
    Alias(TypeAliasType<'db>),
    TypeFunction(FunctionType<'db>),
    /// A module of the project.
    Module(Type<'db>),
}

impl<'db> Named<'db> {
    /// What the value `ty` is to a body in `scope`, unless it is a value the checker only knows
    /// the type of.
    pub(super) fn from_value(db: &'db dyn Db, scope: ScopeId<'db>, ty: Type<'db>) -> Option<Self> {
        match ty {
            Type::FunctionLiteral(function)
                if function.has_known_decorator(db, FunctionDecorators::TYPE_FN) =>
            {
                Some(Self::TypeFunction(function))
            }
            Type::ModuleLiteral(_) => Some(Self::Module(ty)),
            Type::ClassLiteral(class) => Some(Self::Class(class)),
            Type::KnownInstance(KnownInstanceType::TypeAliasType(alias)) => {
                Some(Self::Alias(alias))
            }
            Type::GenericAlias(_) | Type::KnownInstance(_) | Type::SpecialForm(_) => ty
                .in_type_expression(db, scope, None, InferenceFlags::empty())
                .ok()
                .map(Self::Type),
            _ => None,
        }
    }
}

/// The python of a type function and the names it is run with.
#[derive(Clone, Debug, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct TypeFnProgram<'db> {
    pub(super) source: String,
    pub(super) names: Box<[(Name, Named<'db>)]>,
}

#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _, _| Err("it names something whose type depends on it".to_string()),
    heap_size = ruff_memory_usage::heap_size,
)]
pub(super) fn type_fn_program<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
    version: PythonVersion,
) -> Result<TypeFnProgram<'db>, String> {
    let file = function.definition(db).program_file(db);
    let module = parsed_module(db, file.python_file(db)).load(db);
    let node = function.node(db, function.file(db), &module);
    let source = source_text(db, function.file(db));

    let mut read = ModuleReads {
        db,
        scope: global_scope(db, file),
        index: semantic_index(db, file),
        module: &module,
        statements: BTreeMap::new(),
        names: FxIndexMap::default(),
    };
    read.follow(&node.body)?;

    let mut program = String::new();
    for statement in read.statements.values() {
        match statement {
            Run::Source(range) => program.push_str(&source[*range]),
            Run::Import(import) => program.push_str(import),
        }
        program.push('\n');
    }
    program.push_str(&definition_of(node, &source));
    // the names python is given a value for are bound in the module, which the lowering has to
    // know: it imports `Union` from `typing` for a program that binds nothing of that name. what
    // is bound after the body moves no line of it
    for name in read.names.keys() {
        program.extend([name.as_str(), " = ", name.as_str(), "\n"]);
    }

    let lowered = match LOWERING.get() {
        Some(lower) => lower(&program, version)
            .map_err(|error| format!("its body could not be transpiled: {error}"))?,
        None => program,
    };
    Ok(TypeFnProgram {
        source: lowered,
        names: read.names.into_iter().collect(),
    })
}

/// The type function as an ordinary one, whose parameters are the type parameters.
fn definition_of(node: &ast::StmtFunctionDef, source: &str) -> String {
    let parameters = node
        .type_params
        .iter()
        .flat_map(|type_params| type_params.iter())
        .map(|type_param| type_param.name().as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let header = format!("def __by_type_fn__({parameters}):");
    let (Some(first), Some(last)) = (node.body.first(), node.body.last()) else {
        return format!("{header} pass\n");
    };

    // a body on lines of its own is taken from the start of its first line, which keeps its
    // indentation. `type def F[X]: return int` has it on the line of the header
    let line_start = source[..first.start().to_usize()]
        .rfind('\n')
        .map_or(0, |newline| newline + 1);
    let end = last.end().to_usize();
    let header_end = node
        .returns
        .as_ref()
        .map(|returns| returns.end())
        .or_else(|| node.type_params.as_ref().map(|parameters| parameters.end()))
        .unwrap_or_else(|| node.name.end());
    if line_start > header_end.to_usize() {
        format!("{header}\n{}\n", &source[line_start..end])
    } else {
        format!("{header} {}\n", &source[first.start().to_usize()..end])
    }
}

/// Something to run before a body.
enum Run {
    /// A statement of the module.
    Source(TextRange),
    /// One name of an import, without the others the statement has: `import json, models` is not
    /// one python can run where `models` is a module of the project.
    Import(String),
}

/// Collects what a body reads from its module.
struct ModuleReads<'db, 'a> {
    db: &'db dyn Db,
    scope: ScopeId<'db>,
    index: &'a SemanticIndex<'db>,
    module: &'a ParsedModuleRef,
    /// The statements to run before the body, in the order the module has them.
    statements: BTreeMap<TextSize, Run>,
    names: FxIndexMap<Name, Named<'db>>,
}

impl<'db, 'a> ModuleReads<'db, 'a> {
    fn follow(&mut self, body: &'a [ast::Stmt]) -> Result<(), String> {
        let mut pending: Vec<&'a ast::Stmt> = body.iter().collect();
        while let Some(statement) = pending.pop() {
            let mut names = NameReads {
                index: self.index,
                found: Vec::new(),
            };
            names.visit_stmt(statement);
            for name in names.found {
                pending.extend(self.resolve(name)?);
            }
        }
        Ok(())
    }

    /// Works out what the module-level `name` is to the body, and returns the statements that have
    /// to run for it and were not already known to.
    fn resolve(&mut self, name: &Name) -> Result<Vec<&'a ast::Stmt>, String> {
        let db = self.db;
        let global = FileScopeId::global();
        let Some(symbol) = self.index.place_table(global).symbol_id(name) else {
            return Ok(Vec::new());
        };
        if self.names.contains_key(name) {
            return Ok(Vec::new());
        }

        let mut bindings = Vec::new();
        let mut is_outside_import = false;
        let mut is_project_import = false;
        for definition in self
            .index
            .use_def_map(db, global)
            .reachable_symbol_bindings(symbol)
            .filter_map(|binding| binding.binding.definition())
        {
            let kind = definition.kind(db);
            let range = kind.target_range(self.module);
            bindings.push(range);
            if kind.is_import() && !self.index.is_in_type_checking_block(global, range) {
                if self.imports_from_project(kind) {
                    is_project_import = true;
                } else {
                    is_outside_import = true;
                }
            }
        }
        // a builtin, or a name nothing binds
        if bindings.is_empty() {
            return Ok(Vec::new());
        }

        if !is_outside_import
            && let Some(ty) = explicit_global_symbol(db, self.index, name)
                .place
                .ignore_possibly_undefined()
            && let Some(named) = Named::from_value(db, self.scope, ty)
        {
            self.names.insert(name.clone(), named);
            return Ok(Vec::new());
        }
        if is_project_import {
            return Err(format!(
                "`{name}` is a value of another module of the project. a type def can use the \
                 classes, type aliases and type defs of one, but not its values"
            ));
        }

        let mut statements = Vec::new();
        for statement in self.module.suite() {
            for binding in &bindings {
                if !statement.range().contains_range(*binding) {
                    continue;
                }
                let (start, run) = match one_import(statement, *binding) {
                    Some((alias, import)) => (alias.start(), Run::Import(import)),
                    None => (statement.start(), Run::Source(statement.range())),
                };
                if self.statements.insert(start, run).is_none() {
                    statements.push(statement);
                }
            }
        }
        Ok(statements)
    }

    fn imports_from_project(&self, kind: &DefinitionKind<'db>) -> bool {
        let db = self.db;
        let file = self.scope.program_file(db);
        let env = file.program(db).resolver_environment(db);
        let importing = ImportingFile::File(file.file(db), env);
        let imported = match kind {
            DefinitionKind::Import(import) => ModuleName::new(&import.alias(self.module).name),
            DefinitionKind::ImportFrom(import) => {
                ModuleName::from_import_statement(db, importing, import.import(self.module)).ok()
            }
            DefinitionKind::StarImport(import) => {
                ModuleName::from_import_statement(db, importing, import.import(self.module)).ok()
            }
            DefinitionKind::ImportFromSubmodule(import) => {
                ModuleName::from_import_statement(db, importing, import.import(self.module)).ok()
            }
            _ => None,
        };
        imported
            .and_then(|name| resolve_module_confident(db, env, &name))
            .and_then(|module| module.search_path(db).map(SearchPath::is_first_party))
            .unwrap_or(false)
    }
}

/// The part of `statement`, an import, that binds what is at `binding`, as an import of its own.
fn one_import(statement: &ast::Stmt, binding: TextRange) -> Option<(&ast::Alias, String)> {
    let named = |names: &'_ [ast::Alias]| {
        names
            .iter()
            .position(|alias| alias.range().contains_range(binding))
    };
    let written = |alias: &ast::Alias| match &alias.asname {
        Some(asname) => format!("{} as {asname}", alias.name),
        None => alias.name.to_string(),
    };
    match statement {
        ast::Stmt::Import(import) => {
            let alias = &import.names[named(&import.names)?];
            Some((alias, format!("import {}", written(alias))))
        }
        ast::Stmt::ImportFrom(import) => {
            let alias = &import.names[named(&import.names)?];
            let dots = ".".repeat(import.level as usize);
            let module = import.module.as_deref().unwrap_or_default();
            let import = format!("from {dots}{module} import {}", written(alias));
            Some((alias, import))
        }
        _ => None,
    }
}

/// The names of the module's global scope that a statement reads.
struct NameReads<'a, 'db> {
    index: &'a SemanticIndex<'db>,
    found: Vec<&'a Name>,
}

impl<'a> Visitor<'a> for NameReads<'a, '_> {
    fn visit_stmt(&mut self, statement: &'a ast::Stmt) {
        walk_stmt(self, statement);
    }

    fn visit_expr(&mut self, expression: &'a ast::Expr) {
        if let ast::Expr::Name(name) = expression
            && name.ctx.is_load()
            && let Some(scope) = self.index.try_expression_scope_id(expression)
            && self
                .index
                .place_table(scope)
                .symbol_id(&name.id)
                .is_none_or(|symbol| self.index.symbol_resolves_to_global_scope(symbol, scope))
        {
            self.found.push(&name.id);
        }
        walk_expr(self, expression);
    }
}
