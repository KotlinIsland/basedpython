//! reading a pytest mark off the expression that gives it
//!
//! a mark is `pytest.mark.<name>`, read by the type of `pytest.mark` rather than by its spelling,
//! with the arguments every call made of it adds: `pytest.mark.skipif(cond, reason=...)` and
//! `pytest.mark.skipif.with_args(cond)` give `skipif` its condition. an expression that holds one,
//! a name or a module's attribute, is read through the definitions of it that may run at runtime
//! and reach the use, as any other value is, so `skipif = pytest.mark.skipif` then `@skipif(True)`
//! gives the same mark. what a definition holds is read once (see [`definition_marks`])
//!
//! what cannot be read that way, but may be a mark by its type, may be any mark with any arguments

use ruff_db::parsed::{ParsedModuleRef, parsed_module};
use ruff_python_ast::name::Name;
use ruff_python_ast::statement_visitor::{StatementVisitor, walk_stmt};
use ruff_python_ast::{self as ast, HasNodeIndex, NodeIndex};
use ruff_text_size::{Ranged, TextRange};
use ty_module_resolver::{ImportingFile, ModuleName, resolve_module};
use ty_python_core::ast_ids::try_scoped_use_id;
use ty_python_core::definition::{Definition, DefinitionKind, DefinitionState};
use ty_python_core::place::PlaceExprRef;
use ty_python_core::scope::{FileScopeId, NodeWithScopeKind, ScopeId, ScopeKind};
use ty_python_core::{
    EnclosingSnapshotResult, ProgramFile, Truthiness, UseDefMap, global_scope, place_table,
    semantic_index, use_def_map,
};

use super::nodes::runtime_name;
use super::{
    decorator_expression_type, is_mark_generator, may_be_mark_decorator, may_be_mark_generator,
};
use crate::Db;
use crate::types::{ProgramEnvironment, Type};

/// the arguments a mark is given over every call made of it: the positional ones in order, and the
/// keyword ones, a later call's overriding an earlier one's, each with the definition whose scope
/// types it (`Mark.combined_with`)
pub(super) struct MarkArguments<'a, 'db> {
    positional: Vec<(Definition<'db>, &'a ast::Expr)>,
    keywords: Vec<(Definition<'db>, &'a ast::Keyword)>,
    /// a `*` or `**` argument, which may pass anything
    unreadable: bool,
}

impl<'a, 'db> MarkArguments<'a, 'db> {
    pub(super) fn positional(&self) -> &[(Definition<'db>, &'a ast::Expr)] {
        &self.positional
    }

    /// the value of the keyword argument `name`, the last call's when several give it
    pub(super) fn keyword(&self, name: &str) -> Option<(Definition<'db>, &'a ast::Expr)> {
        self.keywords
            .iter()
            .rev()
            .find(|(_, keyword)| keyword.arg.as_ref().is_some_and(|arg| arg == name))
            .map(|(definition, keyword)| (*definition, &keyword.value))
    }

    /// the argument of the parameter `name` at `position`, given by keyword or by position
    pub(super) fn value(
        &self,
        name: &str,
        position: usize,
    ) -> Option<(Definition<'db>, &'a ast::Expr)> {
        self.keyword(name)
            .or_else(|| self.positional.get(position).copied())
    }

    pub(super) fn is_unreadable(&self) -> bool {
        self.unreadable
    }

    /// each keyword argument, over every call, with the definition whose scope types it
    pub(super) fn keywords(&self) -> &[(Definition<'db>, &'a ast::Keyword)] {
        &self.keywords
    }

    /// the name of each keyword argument, over every call
    pub(super) fn keyword_names(&self) -> impl Iterator<Item = &str> {
        self.keywords
            .iter()
            .filter_map(|(_, keyword)| keyword.arg.as_ref().map(ast::Identifier::as_str))
    }
}

/// what an expression gives as a mark
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, get_size2::GetSize)]
pub(super) enum MarkReading {
    /// it is not a mark
    #[default]
    NotAMark,
    /// every value it may hold is a mark that is read, each handed to the visitor
    Read,
    /// it may hold a mark that is not read, which may be any mark with any arguments
    Unreadable,
}

impl MarkReading {
    /// what one of several values an expression may hold makes of it
    fn or(self, other: Self) -> Self {
        match (self, other) {
            (Self::Read, Self::Read) => Self::Read,
            (Self::NotAMark, Self::NotAMark) => Self::NotAMark,
            _ => Self::Unreadable,
        }
    }
}

/// a call made of a mark: the call, in the module of the definition whose scope types it
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, get_size2::GetSize, salsa::SalsaValue)]
struct MarkCall<'db> {
    definition: Definition<'db>,
    call: NodeIndex,
}

/// a mark an expression may give: its name, and the calls made of it, innermost first
#[derive(Clone, Debug, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
struct ReadMark<'db> {
    name: Name,
    calls: Box<[MarkCall<'db>]>,
}

/// the marks an expression or a definition may give, and how they are read
#[derive(Clone, Debug, Default, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct Marks<'db> {
    reading: MarkReading,
    marks: Box<[ReadMark<'db>]>,
}

impl<'db> Marks<'db> {
    fn unreadable() -> Self {
        Self {
            reading: MarkReading::Unreadable,
            marks: Box::default(),
        }
    }

    fn or(self, other: &Self) -> Self {
        let mut marks = self.marks.into_vec();
        for mark in &other.marks {
            if !marks.contains(mark) {
                marks.push(mark.clone());
            }
        }
        Self {
            reading: self.reading.or(other.reading),
            marks: marks.into_boxed_slice(),
        }
    }

    /// the marks with `call` made of each of them
    fn called(self, call: MarkCall<'db>) -> Self {
        Self {
            reading: self.reading,
            marks: self
                .marks
                .into_iter()
                .map(|mark| ReadMark {
                    name: mark.name,
                    calls: mark.calls.iter().copied().chain([call]).collect(),
                })
                .collect(),
        }
    }
}

/// reads the mark `expression`, written in the scope of `definition` and typed there, handing each
/// mark it may give to `visit` with its name and arguments
pub(super) fn read_mark<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    definition: Definition<'db>,
    expression: &ast::Expr,
    visit: &mut dyn FnMut(&str, &MarkArguments<'_, 'db>),
) -> MarkReading {
    let marks = expression_marks(db, env, definition, expression);
    for mark in &marks.marks {
        let modules: Vec<ParsedModuleRef> = mark
            .calls
            .iter()
            .map(|call| parsed_module(db, call.definition.python_file(db)).load(db))
            .collect();
        let mut arguments = MarkArguments {
            positional: Vec::new(),
            keywords: Vec::new(),
            unreadable: false,
        };
        for (call, module) in mark.calls.iter().zip(&modules) {
            let Ok(node) = <&ast::ExprCall>::try_from(module.get_by_index(call.call)) else {
                arguments.unreadable = true;
                continue;
            };
            for argument in &node.arguments.args {
                if argument.is_starred_expr() {
                    arguments.unreadable = true;
                } else {
                    arguments.positional.push((call.definition, argument));
                }
            }
            for keyword in &node.arguments.keywords {
                if keyword.arg.is_none() {
                    arguments.unreadable = true;
                } else {
                    arguments.keywords.push((call.definition, keyword));
                }
            }
        }
        visit(mark.name.as_str(), &arguments);
    }
    marks.reading
}

/// the marks `expression`, written in the scope of `definition`, may give
fn expression_marks<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    definition: Definition<'db>,
    expression: &ast::Expr,
) -> Marks<'db> {
    let marks = match expression {
        ast::Expr::Call(call) => {
            // `mark.with_args(...)` adds its arguments as a call would, whatever they are, while
            // `pytest.mark.with_args` is a mark of that name
            let callee = match call.func.as_ref() {
                ast::Expr::Attribute(attribute)
                    if attribute.attr.as_str() == "with_args"
                        && may_be_mark_decorator(
                            db,
                            env,
                            decorator_expression_type(db, definition, &attribute.value),
                        ) =>
                {
                    attribute.value.as_ref()
                }
                callee => callee,
            };
            expression_marks(db, env, definition, callee).called(MarkCall {
                definition,
                call: call.node_index().load(),
            })
        }
        ast::Expr::Attribute(attribute) => {
            let value = decorator_expression_type(db, definition, &attribute.value);
            if is_mark_generator(db, env, value) {
                Marks {
                    reading: MarkReading::Read,
                    marks: Box::new([ReadMark {
                        name: attribute.attr.id().clone(),
                        calls: Box::default(),
                    }]),
                }
            } else if may_be_mark_generator(db, env, value) {
                Marks::unreadable()
            } else if let Type::ModuleLiteral(module) = value
                && let Some(file) = module.module(db).file(db)
            {
                // a module's attribute is what the module binds to its name once it has run
                let file = ProgramFile::new(db, file, definition.program_file(db).program(db));
                match module_definitions(db, file, attribute.attr.id()) {
                    Some(definitions) => definitions_marks(db, &definitions),
                    None => Marks::unreadable(),
                }
            } else {
                Marks::default()
            }
        }
        ast::Expr::Name(name) => {
            match reaching_definitions(db, definition.program_file(db), name) {
                Some(definitions) => definitions_marks(db, &definitions),
                None => Marks::unreadable(),
            }
        }
        ast::Expr::Named(named) => expression_marks(db, env, definition, &named.value),
        _ => Marks::default(),
    };
    // what reads as no mark, but may be one by its type, is one that is not read
    if marks.reading == MarkReading::NotAMark
        && may_be_mark_decorator(
            db,
            env,
            decorator_expression_type(db, definition, expression),
        )
    {
        return Marks::unreadable();
    }
    marks
}

/// the marks the values `definitions` bind may give
fn definitions_marks<'db>(db: &'db dyn Db, definitions: &[Definition<'db>]) -> Marks<'db> {
    let mut marks: Option<Marks<'db>> = None;
    for definition in definitions {
        let held = definition_marks(db, *definition);
        marks = Some(match marks {
            Some(marks) => marks.or(held),
            None => held.clone(),
        });
    }
    marks.unwrap_or_default()
}

/// the marks the value `definition` binds may give, read once however many uses reach it
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _| Marks::default(),
    heap_size = ruff_memory_usage::heap_size,
)]
fn definition_marks<'db>(db: &'db dyn Db, definition: Definition<'db>) -> Marks<'db> {
    let _home = super::project::HomeComputation::enter("pytest::marks::definition_marks");
    let env = ProgramEnvironment::from_file(definition.program_file(db));
    let module = parsed_module(db, definition.python_file(db)).load(db);
    match definition.kind(db) {
        DefinitionKind::Assignment(assignment) => {
            let value = assignment.value(&module);
            let target = assignment.target(&module);
            // an unpacking of a tuple display binds each target its element
            match unpacked_value(&module, value, target) {
                Some(value) => expression_marks(db, &env, definition, value),
                None if !matches!(value, ast::Expr::Tuple(_) | ast::Expr::List(_))
                    && assignment.unpack().is_none() =>
                {
                    expression_marks(db, &env, definition, value)
                }
                None => by_type(db, &env, definition, target),
            }
        }
        DefinitionKind::AnnotatedAssignment(assignment) => match assignment.value(&module) {
            Some(value) => expression_marks(db, &env, definition, value),
            None => Marks::default(),
        },
        DefinitionKind::NamedExpression(named) => {
            expression_marks(db, &env, definition, &named.node(&module).value)
        }
        DefinitionKind::ImportFrom(import) => {
            let name = import.alias(&module).name.id.clone();
            imported_marks(db, definition, import.import(&module), &name)
        }
        DefinitionKind::StarImport(import) => {
            let Some(symbol) = definition.place(db).as_symbol() else {
                return Marks::unreadable();
            };
            let name = place_table(db, definition.scope(db))
                .symbol(symbol)
                .name()
                .clone();
            imported_marks(db, definition, import.import(&module), &name)
        }
        // a function, a class or a module is no mark
        DefinitionKind::Function(_) | DefinitionKind::Class(_) | DefinitionKind::Import(_) => {
            Marks::default()
        }
        _ => Marks::unreadable(),
    }
}

/// what an expression nothing here reads gives: any mark when it may be one by its type
fn by_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    definition: Definition<'db>,
    expression: &ast::Expr,
) -> Marks<'db> {
    if may_be_mark_decorator(
        db,
        env,
        decorator_expression_type(db, definition, expression),
    ) {
        Marks::unreadable()
    } else {
        Marks::default()
    }
}

/// the marks `from ... import name` binds, read off the module it imports from
fn imported_marks<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    import: &ast::StmtImportFrom,
    name: &Name,
) -> Marks<'db> {
    match imported_definitions(db, definition, import, name) {
        Some(definitions) => definitions_marks(db, &definitions),
        None => Marks::unreadable(),
    }
}

/// the definitions of `name` the module `from ... import name`, the statement of `definition`,
/// imports from binds once it has run (see [`module_definitions`]), or `None` when the module does
/// not resolve or what it binds is not read
fn imported_definitions<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    import: &ast::StmtImportFrom,
    name: &Name,
) -> Option<Vec<Definition<'db>>> {
    let program_file = definition.program_file(db);
    let importing_file =
        ImportingFile::File(program_file.file(db), program_file.resolver_environment(db));
    let file = ModuleName::from_import_statement(db, importing_file, import)
        .ok()
        .and_then(|module_name| resolve_module(db, importing_file, &module_name))
        .and_then(|module| module.file(db))?;
    let file = ProgramFile::new(db, file, program_file.program(db));
    module_definitions(db, file, name)
}

/// the definitions the value `definition` binds is read through: the definitions of the name a
/// `from ... import` imports in the module it imports from, or `definition` itself for any other
/// binding. `None` when what an import binds is not read
pub(super) fn value_definitions<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
) -> Option<Vec<Definition<'db>>> {
    let DefinitionKind::ImportFrom(import) = definition.kind(db) else {
        return Some(vec![definition]);
    };
    let module = parsed_module(db, definition.python_file(db)).load(db);
    let name = import.alias(&module).name.id.clone();
    imported_definitions(db, definition, import.import(&module), &name)
}

/// the definitions of `name` that `scope`, a module or a class body, may hold once it has run at
/// runtime, with whether it may hold none. `None` when what it holds is not read
///
/// a binding the checker takes never to run but that may run at runtime may be what the scope
/// holds, wherever it is: it is one more value the name may have. a binding the checker takes to be
/// what the scope holds that never runs at runtime leaves what the name holds there unread, as it
/// may be one the checker takes that binding to replace. a loop's header stands for the bindings
/// that reach the top of the loop from its body, which are what it gives
pub(super) fn end_of_scope_runtime_definitions<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
    name: &Name,
) -> Option<(Vec<Definition<'db>>, bool)> {
    let table = place_table(db, scope);
    let Some(symbol) = table.symbol_id(name) else {
        return Some((Vec::new(), true));
    };
    let use_def = use_def_map(db, scope);
    let mut definitions = Vec::new();
    let mut may_be_unbound = false;
    for binding in use_def.end_of_scope_symbol_bindings(symbol) {
        match binding.binding {
            DefinitionState::Defined(definition) => {
                if let DefinitionKind::LoopHeader(_) = definition.kind(db) {
                    loop_header_definitions(db, use_def, definition, &mut definitions);
                    continue;
                }
                if !definition_may_run(db, definition) {
                    return None;
                }
                if !definitions.contains(&definition) {
                    definitions.push(definition);
                }
            }
            DefinitionState::Undefined | DefinitionState::Deleted => may_be_unbound = true,
        }
    }
    let unreachable = unreachable_runtime_definitions(db, scope);
    let start = unreachable.partition_point(|(bound, _)| bound < name);
    for (_, definition) in unreachable[start..]
        .iter()
        .take_while(|(bound, _)| bound == name)
    {
        if !definitions.contains(definition) {
            definitions.push(*definition);
        }
    }
    Some((definitions, may_be_unbound))
}

/// add to `definitions` those that may run at runtime among the ones that reach the top of the loop
/// whose header is `header` from its body. one that never runs leaves the name holding what it held
/// before, which reaches the end of the loop by the other ways into it
fn loop_header_definitions<'db>(
    db: &'db dyn Db,
    use_def: &UseDefMap<'db>,
    header: Definition<'db>,
    definitions: &mut Vec<Definition<'db>>,
) {
    let mut pending = vec![header];
    let mut seen = vec![header];
    while let Some(header) = pending.pop() {
        let DefinitionKind::LoopHeader(kind) = header.kind(db) else {
            continue;
        };
        for live in use_def
            .loop_header(kind.loop_header_id())
            .bindings_for_place(kind.place())
        {
            let Some(definition) = use_def.definition(live.binding()).definition() else {
                continue;
            };
            if let DefinitionKind::LoopHeader(_) = definition.kind(db) {
                if !seen.contains(&definition) {
                    seen.push(definition);
                    pending.push(definition);
                }
            } else if definition_may_run(db, definition) && !definitions.contains(&definition) {
                definitions.push(definition);
            }
        }
    }
}

/// the definitions of `name` a module binds once it has run that may run at runtime
pub(super) fn module_definitions<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    name: &str,
) -> Option<Vec<Definition<'db>>> {
    let scope = global_scope(db, file);
    let table = place_table(db, scope);
    let symbol = table.symbol_id(name)?;
    let mut definitions = Vec::new();
    for binding in use_def_map(db, scope).end_of_scope_symbol_bindings(symbol) {
        match binding.binding {
            DefinitionState::Defined(definition) => {
                if definition_may_run(db, definition) && !definitions.contains(&definition) {
                    definitions.push(definition);
                }
            }
            DefinitionState::Undefined | DefinitionState::Deleted => {}
        }
    }
    // a binding the checker takes never to run may run at runtime, and then be what the module
    // holds: where it would be is not read
    let unreachable = unreachable_runtime_definitions(db, scope);
    let start = unreachable.partition_point(|(bound, _)| bound.as_str() < name);
    if definitions.is_empty()
        || unreachable[start..]
            .iter()
            .take_while(|(bound, _)| bound.as_str() == name)
            .any(|(_, definition)| !definitions.contains(definition))
    {
        return None;
    }
    Some(definitions)
}

/// the definitions of `scope` that the checker takes never to run but that may run at runtime, with
/// the names they bind, sorted by name
///
/// whether a binding is reachable may infer a condition, which may ask what reaches a name read in
/// it. none is the fixpoint's start
#[salsa::tracked(
    returns(deref),
    cycle_initial = |_, _, _, _| Box::default(),
    heap_size = ruff_memory_usage::heap_size,
)]
fn unreachable_runtime_definitions<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
) -> Box<[(Name, Definition<'db>)]> {
    let _home =
        super::project::HomeComputation::enter("pytest::marks::unreachable_runtime_definitions");
    let file = scope.program_file(db);
    // the bundled stubs are indexed against the configured python version and platform, which
    // drops the bindings their guards leave out: those stubs describe the standard library as
    // the checker takes it, with nothing more that may run
    if file.file(db).path(db).is_vendored_path() {
        return Box::default();
    }
    let module = parsed_module(db, file.python_file(db)).load(db);
    let index = semantic_index(db, file);
    let table = place_table(db, scope);
    let mut definitions: Vec<(Name, Definition<'db>)> = Vec::new();
    for (_, definition, _) in use_def_map(db, scope).definitions_with_usage() {
        if let Some(symbol) = definition.place(db).as_symbol()
            && !crate::reachability::is_range_reachable(
                db,
                index,
                scope.file_scope_id(db),
                definition.full_range(db, &module).range(),
            )
            && definition_may_run(db, definition)
        {
            definitions.push((table.symbol(symbol).name().clone(), definition));
        }
    }
    definitions.sort_by(|(left, _), (right, _)| left.cmp(right));
    definitions.into_boxed_slice()
}

/// the definitions of `name`, read in `file`, that may run at runtime and reach the use, or `None`
/// when what reaches it is not read. a class body looks a name it has not bound where it reads it
/// up among the module's globals as they are when the class statement runs
pub(super) fn reaching_definitions<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    name: &ast::ExprName,
) -> Option<Vec<Definition<'db>>> {
    // the scope the name is read in, which a comprehension or function body has of its own
    let scope = semantic_index(db, file)
        .try_expression_scope_id(&ast::ExprRef::Name(name))?
        .to_scope_id(db, file);
    let table = place_table(db, scope);
    let is_bound_here = table
        .symbol_id(&name.id)
        .is_some_and(|symbol| table.symbol(symbol).is_bound());
    let mut definitions = Vec::new();
    let mut may_be_unbound = !is_bound_here;
    if is_bound_here {
        // a name the semantic index records no use of, such as one a `.by` lowering writes, is
        // not read
        let use_id = try_scoped_use_id(db, file, ast::ExprRef::Name(name))?;
        for binding in use_def_map(db, scope).bindings_at_use(use_id) {
            match binding.binding {
                // the checker's view of what reaches the use takes `TYPE_CHECKING` to be true, and
                // the python version and platform to be the configured ones, none of which holds
                // at runtime, so the bindings that may run there are taken
                DefinitionState::Defined(definition) => {
                    if definition_may_run(db, definition) && !definitions.contains(&definition) {
                        definitions.push(definition);
                    }
                }
                DefinitionState::Undefined | DefinitionState::Deleted => may_be_unbound = true,
            }
        }
    }
    // the checker does not record a binding it takes never to run, such as one under `else` of
    // `if TYPE_CHECKING`, which may run at runtime: where it would reach the use is not read
    let unreachable = unreachable_runtime_definitions(db, scope);
    let start = unreachable.partition_point(|(bound, _)| *bound < name.id);
    if unreachable[start..]
        .iter()
        .take_while(|(bound, _)| *bound == name.id)
        .any(|(_, definition)| !definitions.contains(definition))
    {
        return None;
    }
    if !may_be_unbound {
        return Some(definitions);
    }
    match scope.node(db).scope_kind() {
        // an unbound name is an error that stops the module, which then runs no test
        ScopeKind::Module => Some(definitions),
        ScopeKind::Class => {
            let index = semantic_index(db, file);
            let module_table = place_table(db, global_scope(db, file));
            let Some(symbol) = module_table.symbol_id(&name.id) else {
                // a builtin
                return Some(definitions);
            };
            let EnclosingSnapshotResult::FoundBindings(bindings) = index.enclosing_snapshot(
                db,
                FileScopeId::global(),
                PlaceExprRef::Symbol(module_table.symbol(symbol)),
                scope.file_scope_id(db),
            ) else {
                return None;
            };
            for binding in bindings {
                if let DefinitionState::Defined(definition) = binding.binding
                    && definition_may_run(db, definition)
                    && !definitions.contains(&definition)
                {
                    definitions.push(definition);
                }
            }
            Some(definitions)
        }
        // a name the module never binds is a builtin
        _ if place_table(db, global_scope(db, file))
            .symbol_id(&name.id)
            .is_none_or(|symbol| {
                !place_table(db, global_scope(db, file))
                    .symbol(symbol)
                    .is_bound()
            }) =>
        {
            Some(definitions)
        }
        _ => {
            for definition in module_definitions(db, file, &name.id)? {
                if !definitions.contains(&definition) {
                    definitions.push(definition);
                }
            }
            Some(definitions)
        }
    }
}

/// whether `expression` is a name of the builtin `builtin` that may resolve to it (see
/// [`may_be_builtin`])
pub(super) fn names_builtin<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    expression: &ast::Expr,
    builtin: &str,
) -> bool {
    matches!(expression, ast::Expr::Name(name)
        if name.id == builtin && may_be_builtin(db, file, name))
}

/// whether `name`, read in `file`, may be the builtin of its name
///
/// python looks a name up in the scope it is read in, then, from a function, in the functions around
/// it, then among the module's globals and last among the builtins. a class body is looked in only
/// by its own code, and a function's own name never goes further, since reading it unbound is an
/// error. a module or class body whose bindings may not have run when the name is read lets the
/// lookup go on: one the checker does not record as certain, or one that cannot run at runtime, as a
/// binding under `if TYPE_CHECKING:` cannot. a class body reads the module's globals as they are
/// when the class statement runs, and a function as they are once the module has run
pub(super) fn may_be_builtin<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    name: &ast::ExprName,
) -> bool {
    fn leaves_unbound<'db>(
        db: &'db dyn Db,
        mut bindings: impl Iterator<Item = DefinitionState<'db>>,
    ) -> bool {
        bindings.any(|binding| match binding {
            DefinitionState::Defined(definition) => !definition_may_run(db, definition),
            DefinitionState::Undefined | DefinitionState::Deleted => true,
        })
    }

    let index = semantic_index(db, file);
    let Some(start) = index.try_expression_scope_id(&ast::ExprRef::Name(name)) else {
        return true;
    };
    let mut current = start;
    let mut previous: Option<FileScopeId> = None;
    loop {
        let scope = current.to_scope_id(db, file);
        let table = place_table(db, scope);
        if let Some(symbol) = table.symbol_id(&name.id) {
            let declared = table.symbol(symbol);
            if declared.is_nonlocal() {
                return false;
            }
            if declared.is_global() && !current.is_global() {
                previous = Some(current);
                current = FileScopeId::global();
                continue;
            }
            if declared.is_bound() {
                if scope.node(db).scope_kind().is_function_like() {
                    return false;
                }
                let use_def = use_def_map(db, scope);
                let unbound = if current == start {
                    let Some(use_id) = try_scoped_use_id(db, file, ast::ExprRef::Name(name)) else {
                        return true;
                    };
                    leaves_unbound(
                        db,
                        use_def
                            .bindings_at_use(use_id)
                            .map(|binding| binding.binding),
                    )
                } else if let Some(class) = previous
                    && current.is_global()
                    && class.to_scope_id(db, file).node(db).scope_kind().is_class()
                {
                    match index.enclosing_snapshot(
                        db,
                        current,
                        PlaceExprRef::Symbol(declared),
                        class,
                    ) {
                        EnclosingSnapshotResult::FoundBindings(bindings) => {
                            leaves_unbound(db, bindings.map(|binding| binding.binding))
                        }
                        _ => true,
                    }
                } else {
                    leaves_unbound(
                        db,
                        use_def
                            .end_of_scope_symbol_bindings(symbol)
                            .map(|binding| binding.binding),
                    )
                };
                if !unbound {
                    return false;
                }
            }
        }
        // a class body around the scope is not looked in
        let mut parent = index.parent_scope_id(current);
        while let Some(scope) = parent
            && scope.to_scope_id(db, file).node(db).scope_kind().is_class()
        {
            parent = index.parent_scope_id(scope);
        }
        let Some(parent) = parent else {
            return true;
        };
        previous = Some(current);
        current = parent;
    }
}

/// the definitions of `name`, used in `scope`, that reach the use, every one the checker records
/// whether or not it takes it to run: it takes `TYPE_CHECKING` to be true and the python version
/// and platform to be the configured ones, so code it does not reach may run. what names in the
/// conditions of the code around a binding resolve to is read this way, so that reading whether
/// the binding may run does not ask itself
pub(super) fn statically_reaching_definitions<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
    name: &ast::ExprName,
) -> Vec<Definition<'db>> {
    let file = scope.program_file(db);
    // the scope the name is read in, which a comprehension or function body has of its own
    let Some(scope) = semantic_index(db, file).try_expression_scope_id(&ast::ExprRef::Name(name))
    else {
        return Vec::new();
    };
    let scope = scope.to_scope_id(db, file);
    let table = place_table(db, scope);
    let is_bound_here = table
        .symbol_id(&name.id)
        .is_some_and(|symbol| table.symbol(symbol).is_bound());
    let mut definitions = Vec::new();
    let mut may_be_unbound = !is_bound_here;
    if is_bound_here {
        let Some(use_id) = try_scoped_use_id(db, file, ast::ExprRef::Name(name)) else {
            return definitions;
        };
        for binding in use_def_map(db, scope).bindings_at_use(use_id) {
            match binding.binding {
                DefinitionState::Defined(definition) => {
                    if !definitions.contains(&definition) {
                        definitions.push(definition);
                    }
                }
                DefinitionState::Undefined | DefinitionState::Deleted => may_be_unbound = true,
            }
        }
    }
    if may_be_unbound
        && scope != global_scope(db, file)
        && let Some(resolution) =
            crate::place::definitions::definitions_for_module_global(db, file, &name.id)
    {
        for definition in resolution.definitions() {
            if !definitions.contains(definition) {
                definitions.push(*definition);
            }
        }
    }
    definitions
}

/// whether `definition` may run at runtime, as far as the conditions of the `if` statements around
/// it in its module or class body are read at runtime (see [`range_may_run`])
pub(super) fn definition_may_run<'db>(db: &'db dyn Db, definition: Definition<'db>) -> bool {
    let module = parsed_module(db, definition.python_file(db)).load(db);
    range_may_run(
        db,
        definition.scope(db),
        definition.full_range(db, &module).range(),
    )
}

/// whether code at `range` in `scope`, a module or class body, may run at runtime: the conditions of
/// the `if` statements around it are read as they are at runtime, where `TYPE_CHECKING` is false and
/// the python version may be any from the configured one on, and the class statements around it
/// may run too
pub(super) fn range_may_run<'db>(db: &'db dyn Db, scope: ScopeId<'db>, range: TextRange) -> bool {
    let file = scope.program_file(db);
    let module = parsed_module(db, file.python_file(db)).load(db);
    let index = semantic_index(db, file);
    let minimum = file.python_version(db);
    let mut scope_id = scope.file_scope_id(db);
    loop {
        let scope = scope_id.to_scope_id(db, file);
        let names = |expression: &ast::Expr| runtime_name(db, scope, expression);
        let body = match scope.node(db) {
            NodeWithScopeKind::Module => Some(&module.suite()[..]),
            NodeWithScopeKind::Class(class) => Some(&class.node(&module).body[..]),
            // what runs in a function is decided where it is called
            NodeWithScopeKind::Function(_) | NodeWithScopeKind::Lambda(_) => return true,
            // a comprehension runs where it is written
            _ => None,
        };
        if let Some(body) = body
            && !super::fixtures::may_run_at_runtime(body, range, minimum, &names)
        {
            return false;
        }
        match index.parent_scope_id(scope_id) {
            Some(parent) => scope_id = parent,
            None => return true,
        }
    }
}

/// what `condition`, written in the scope of `definition`, is at runtime: it is read as it is at
/// runtime where it is a condition on the python version or `TYPE_CHECKING`, and otherwise by its
/// type, unless that type depends on the configured python version, platform or `TYPE_CHECKING`,
/// which do not hold at runtime. pytest evaluates a string condition as an expression, which is read
/// only where it is a constant
pub(super) fn runtime_condition<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    definition: Definition<'db>,
    condition: &ast::Expr,
) -> Truthiness {
    if let ast::Expr::StringLiteral(string) = condition {
        let Ok(parsed) = ruff_python_parser::parse_expression(string.value.to_str()) else {
            return Truthiness::Ambiguous;
        };
        return match parsed.expr() {
            ast::Expr::BooleanLiteral(literal) => Truthiness::from(literal.value),
            ast::Expr::NoneLiteral(_) => Truthiness::AlwaysFalse,
            ast::Expr::NumberLiteral(ast::ExprNumberLiteral {
                value: ast::Number::Int(value),
                ..
            }) => Truthiness::from(*value != ast::Int::ZERO),
            _ => Truthiness::Ambiguous,
        };
    }
    let scope = definition.scope(db);
    let names = |expression: &ast::Expr| runtime_name(db, scope, expression);
    let minimum = definition.program_file(db).python_version(db);
    match super::fixtures::runtime_truthiness(condition, minimum, &names) {
        Truthiness::Ambiguous => {}
        Truthiness::Uninhabited => return Truthiness::AlwaysFalse,
        truthiness => return truthiness,
    }
    if mentions_runtime_name(db, scope, condition) {
        return Truthiness::Ambiguous;
    }
    match decorator_expression_type(db, definition, condition).bool(db, env) {
        Truthiness::Uninhabited => Truthiness::AlwaysFalse,
        truthiness => truthiness,
    }
}

/// whether `expression`, written in `scope`, reads the python version, the platform or
/// `TYPE_CHECKING`
fn mentions_runtime_name<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
    expression: &ast::Expr,
) -> bool {
    struct Mentions<'db> {
        db: &'db dyn Db,
        scope: ScopeId<'db>,
        found: bool,
    }

    impl<'ast> ruff_python_ast::visitor::Visitor<'ast> for Mentions<'_> {
        fn visit_expr(&mut self, expression: &'ast ast::Expr) {
            if self.found {
                return;
            }
            match expression {
                ast::Expr::Name(_) | ast::Expr::Attribute(_)
                    if runtime_name(self.db, self.scope, expression).is_some() =>
                {
                    self.found = true;
                }
                // a comprehension or lambda reads its names in a scope of its own
                ast::Expr::Lambda(_)
                | ast::Expr::ListComp(_)
                | ast::Expr::SetComp(_)
                | ast::Expr::DictComp(_)
                | ast::Expr::Generator(_) => self.found = true,
                expression => ruff_python_ast::visitor::walk_expr(self, expression),
            }
        }
    }

    let mut mentions = Mentions {
        db,
        scope,
        found: false,
    };
    ruff_python_ast::visitor::Visitor::visit_expr(&mut mentions, expression);
    mentions.found
}

/// the element of the tuple display `value` an unpacking assignment binds to `target`, one of the
/// names its targets hold: `a, b = pytest.mark.skip, pytest.mark.slow` binds the second to `b`
fn unpacked_value<'ast>(
    module: &'ast ParsedModuleRef,
    value: &'ast ast::Expr,
    target: &ast::Expr,
) -> Option<&'ast ast::Expr> {
    struct Statement<'ast> {
        value: &'ast ast::Expr,
        found: Option<&'ast ast::StmtAssign>,
    }

    impl<'ast> StatementVisitor<'ast> for Statement<'ast> {
        fn visit_stmt(&mut self, statement: &'ast ast::Stmt) {
            if let ast::Stmt::Assign(assign) = statement
                && assign.value.range() == self.value.range()
            {
                self.found = Some(assign);
            } else {
                walk_stmt(self, statement);
            }
        }
    }

    fn element<'ast>(
        pattern: &ast::Expr,
        value: &'ast ast::Expr,
        target: &ast::Expr,
    ) -> Option<&'ast ast::Expr> {
        if pattern.range() == target.range() {
            return Some(value);
        }
        let (patterns, values) = match (pattern, value) {
            (ast::Expr::Tuple(pattern), ast::Expr::Tuple(value)) => (&pattern.elts, &value.elts),
            (ast::Expr::List(pattern), ast::Expr::Tuple(value)) => (&pattern.elts, &value.elts),
            (ast::Expr::Tuple(pattern), ast::Expr::List(value)) => (&pattern.elts, &value.elts),
            (ast::Expr::List(pattern), ast::Expr::List(value)) => (&pattern.elts, &value.elts),
            _ => return None,
        };
        if patterns.len() != values.len()
            || patterns
                .iter()
                .chain(values)
                .any(ast::Expr::is_starred_expr)
        {
            return None;
        }
        patterns
            .iter()
            .zip(values)
            .find_map(|(pattern, value)| element(pattern, value, target))
    }

    let mut statement = Statement { value, found: None };
    statement.visit_body(module.suite());
    statement
        .found?
        .targets
        .iter()
        .find_map(|pattern| element(pattern, value, target))
}
