//! the creation readings: the program as a value evaluated while a class statement runs sees it
//!
//! django decides what it adds to a model — the reverse accessors of the relations declared to
//! it, the links multi-table inheritance adds, the fields it copies from abstract parents, the
//! `Meta` it pops — from values it evaluates while each class statement runs: the options of the
//! model's `Meta`, the arguments of its fields, its bases. such a value sees exactly what the
//! classes created before it contributed, and nothing of the model being made or of any model
//! made after it
//!
//! the checker reads those values in readings of the program of their own, identified by
//! [`CreationReading`]:
//!
//! - in the [`CreationReading::Lazy`] reading nothing django adds to a model is known. it is the
//!   reading every ordinary query of a creation-reading file runs in, and the one a function body
//!   is read in, since a function may run at any time
//! - any other value is read in the [`CreationReading::At`] reading of the statement python runs
//!   to evaluate it: the innermost class statement holding it, whose body runs as the statement
//!   does, or else the statement itself. there, what django adds to a model is known for the
//!   models python has certainly created by the time it runs that statement, and for those of a
//!   module certainly executed before this one
//!
//! an `At` reading reads the files of the `Lazy` one (see [`ty_python_core::Program`]), and is
//! entered only where what django adds to a model is worked out from the model's own values:
//! through [`infer_creation_definition_types`], the bindings and standalone expressions such an
//! inference reads in turn, and the type operations on what it reads, never by an ordinary query.
//! so whatever a reading answers from what django adds, it consulted only models created strictly
//! earlier: by an earlier statement of the same module, or in a module the import graph places
//! strictly before this one. that is what keeps what django adds from ever depending on itself
//!
//! a region's queries are keyed by the region alone, and each region has one creation reading of
//! its own, so every query that infers a type for a region — an inference, a reachability or
//! narrowing analysis, a match pattern's analysis — has a twin that answers it in that reading.
//! a reader holding an environment asks [`reads_own`] which of the two it reads, through the
//! `_in` form of the query. the analyses of narrowing and reachability take an environment
//! wherever they infer, as does every reachability an inference evaluates, so none of them can
//! read a region in a reading other than its reader's. what still decides reachability in a
//! region's own reading is what no creation reading tells anything else: whether a binding is
//! made only for the checker (`made_only_for_the_checker`), which reads `TYPE_CHECKING` off the
//! syntax, which implicit module globals a module re-exports, and the checks that only report,
//! which a creation reading never runs to any effect
//!
//! a creation reading never reaches the ordinary one, which answers what django adds from the
//! creation readings: see [`ty_python_core::ReadingGuard`]

use ruff_db::PythonFile;
use ruff_db::files::File;
use ruff_db::parsed::parsed_module;
use ruff_python_ast as ast;
use ruff_text_size::{Ranged, TextRange, TextSize};
use rustc_hash::{FxHashMap, FxHashSet};
use ty_module_resolver::{ImportingFile, KnownModule, ModuleName, file_to_module, resolve_module};
use ty_python_core::definition::Definition;
use ty_python_core::expression::Expression;
use ty_python_core::predicate::{PatternPredicate, PatternSubject};
use ty_python_core::scope::{FileScopeId, NodeWithScopeRef, ScopeKind};
use ty_python_core::{
    CreationReading, Program, ProgramFile, SemanticIndex, Truthiness, semantic_index,
};

use crate::reachability::literal_condition_truthiness;
use crate::types::context::ProgramEnvironment;
use crate::types::infer::infer_creation_definition_types;
use crate::types::{Type, binding_type};
use crate::{Db, FxIndexSet};

/// a statement of a module, by its range
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) struct Statement {
    pub(crate) file: File,
    pub(crate) start: u32,
    pub(crate) end: u32,
}

impl Statement {
    /// the creation reading of the statement, the one a value it evaluates is read in
    fn reading(self) -> CreationReading {
        CreationReading::At {
            file: self.file,
            offset: self.start,
        }
    }

    /// whether a reading of this statement may read `other`, a statement of the same module, in
    /// `other`'s own reading: one that ends before this one starts, or one this one holds, whose
    /// values are evaluated while this one runs
    fn may_read(self, other: Self) -> bool {
        other.end <= self.start || (self.start <= other.start && other.end <= self.end)
    }
}

/// the owner [`Step`] names for a statement of the module's own body, which no statement owns
const MODULE_BODY: u32 = u32::MAX;

/// one step of the path from a module's body down to one of its statements: the block the
/// statement is in, named by the statement that owns the block ([`MODULE_BODY`] for the module's
/// own body) and which of that statement's blocks it is, and the statement's index in that block
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, get_size2::GetSize)]
struct Step {
    owner: u32,
    block: u32,
    index: u32,
    kind: BlockKind,
}

/// how much of a block python has certainly run once it completes the statement owning it
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, get_size2::GetSize)]
enum BlockKind {
    /// all of it: a class body, and the module's own body, which python runs to its end
    /// whenever it completes the statement, and the branch of an `if` its tests take whatever
    /// the program (see [`taken_branch`])
    RunsToEnd,
    /// the body of a `try`, which an exception a handler catches may cut short, but whose `else`
    /// runs only once it has run to its end
    TryBody,
    /// the `else` of a `try`
    TryElse,
    /// any part of it or none: another branch of an `if`, a handler of a `try`, the body of a
    /// loop, a `with` or a `match` case, the `else` of a `let`
    Partial,
}

/// a block of a compound statement, numbered among the statement's blocks
struct Block<'a> {
    number: u32,
    kind: BlockKind,
    statements: &'a [ast::Stmt],
}

/// the blocks of the compound statement `statement` whose statements python runs as part of
/// running it. a function body runs only when the function is called, and is none of them
fn blocks(statement: &ast::Stmt) -> Vec<Block<'_>> {
    let blocks: Vec<(BlockKind, &[ast::Stmt])> = match statement {
        ast::Stmt::ClassDef(class) => vec![(BlockKind::RunsToEnd, &class.body)],
        ast::Stmt::If(if_) => {
            let tests = std::iter::once(Some(&*if_.test)).chain(
                if_.elif_else_clauses
                    .iter()
                    .map(|clause| clause.test.as_ref()),
            );
            let taken = taken_branch(tests);
            std::iter::once(&*if_.body)
                .chain(if_.elif_else_clauses.iter().map(|clause| &*clause.body))
                .enumerate()
                .map(|(branch, body)| {
                    let kind = if taken == Some(branch) {
                        BlockKind::RunsToEnd
                    } else {
                        BlockKind::Partial
                    };
                    (kind, body)
                })
                .collect()
        }
        ast::Stmt::For(for_) => vec![
            (BlockKind::Partial, &for_.body),
            (BlockKind::Partial, &for_.orelse),
        ],
        ast::Stmt::While(while_) => vec![
            (BlockKind::Partial, &while_.body),
            (BlockKind::Partial, &while_.orelse),
        ],
        ast::Stmt::With(with) => vec![(BlockKind::Partial, &with.body)],
        ast::Stmt::Let(let_) => vec![(BlockKind::Partial, &let_.orelse)],
        ast::Stmt::Try(try_) => std::iter::once((BlockKind::TryBody, &*try_.body))
            .chain(try_.handlers.iter().map(|handler| match handler {
                ast::ExceptHandler::ExceptHandler(handler) => (BlockKind::Partial, &*handler.body),
            }))
            .chain([
                (BlockKind::TryElse, &*try_.orelse),
                (BlockKind::Partial, &*try_.finalbody),
            ])
            .collect(),
        ast::Stmt::Match(match_) => match_
            .cases
            .iter()
            .map(|case| (BlockKind::Partial, &*case.body))
            .collect(),
        _ => Vec::new(),
    };
    (0..)
        .zip(blocks)
        .map(|(number, (kind, statements))| Block {
            number,
            kind,
            statements,
        })
        .collect()
}

/// which branch of an `if` its tests, `None` for the `else`, take whatever the program: the first
/// whose test is always true once every test before it is always false. a test is read without
/// types, from the truthiness of the literals it is made of (`True`, `False`, `None`, an integer,
/// a string or bytes) through `and`, `or`, `not` and conditional expressions: `if True:`, `if 0:`
/// and `if flag or True:` are decided, `if flag:` is not
fn taken_branch<'a>(tests: impl Iterator<Item = Option<&'a ast::Expr>>) -> Option<usize> {
    for (branch, test) in tests.enumerate() {
        let Some(test) = test else {
            return Some(branch);
        };
        match literal_condition_truthiness(test) {
            Truthiness::AlwaysTrue => return Some(branch),
            Truthiness::AlwaysFalse => {}
            Truthiness::Ambiguous | Truthiness::Uninhabited => return None,
        }
    }
    None
}

/// the statement of `block` that holds `position`, with its index
fn statement_holding(block: &[ast::Stmt], position: TextSize) -> Option<(u32, &ast::Stmt)> {
    let index = block.partition_point(|statement| statement.end() <= position);
    let statement = block.get(index)?;
    if !statement.range().contains_inclusive(position) {
        return None;
    }
    Some((u32::try_from(index).ok()?, statement))
}

/// the path from `module`'s body down to the statement python runs to evaluate what stands at
/// `position`: the innermost class statement holding it, whose body is run as one, or without
/// one the innermost statement holding it that is not run as part of a block of its own
fn execution_statement(module: &[ast::Stmt], position: TextSize) -> Option<(TextRange, Vec<Step>)> {
    let mut path = Vec::new();
    let mut class = None;
    let mut block = module;
    let mut owner = MODULE_BODY;
    let mut number = 0;
    let mut kind = BlockKind::RunsToEnd;
    loop {
        let (index, statement) = statement_holding(block, position)?;
        path.push(Step {
            owner,
            block: number,
            index,
            kind,
        });
        if statement.is_class_def_stmt() {
            class = Some((statement.range(), path.clone()));
        }
        let Some(inner) = block_holding(statement, position) else {
            return Some(class.unwrap_or((statement.range(), path)));
        };
        owner = statement.start().to_u32();
        number = inner.number;
        kind = inner.kind;
        block = inner.statements;
    }
}

/// the block of `statement` that holds `position`, if one does
fn block_holding(statement: &ast::Stmt, position: TextSize) -> Option<Block<'_>> {
    blocks(statement).into_iter().find(|block| {
        block
            .statements
            .first()
            .is_some_and(|first| first.start() <= position)
            && block
                .statements
                .last()
                .is_some_and(|last| position <= last.end())
    })
}

/// the path from `module`'s body down to the statement that starts at `start`
fn path_to(module: &[ast::Stmt], start: TextSize) -> Option<(TextRange, Vec<Step>)> {
    let mut path = Vec::new();
    let mut block = module;
    let mut owner = MODULE_BODY;
    let mut number = 0;
    let mut kind = BlockKind::RunsToEnd;
    loop {
        let (index, statement) = statement_holding(block, start)?;
        path.push(Step {
            owner,
            block: number,
            index,
            kind,
        });
        if statement.start() == start {
            return Some((statement.range(), path));
        }
        let inner = block_holding(statement, start)?;
        owner = statement.start().to_u32();
        number = inner.number;
        kind = inner.kind;
        block = inner.statements;
    }
}

/// whether `scope` runs lazily: it is, or is inside, a function, a lambda or a type alias's value
fn is_lazy(db: &dyn Db, file: ProgramFile<'_>, scope: FileScopeId) -> bool {
    semantic_index(db, file)
        .ancestor_scopes(scope)
        .any(|(_, scope)| {
            matches!(
                scope.kind(),
                ScopeKind::Function | ScopeKind::Lambda | ScopeKind::TypeAlias
            )
        })
}

/// the statement python runs to evaluate a region of `file` in the scope `scope` at `position`
/// (see [`execution_statement`]): `None` for one that runs lazily
fn region_statement<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    scope: FileScopeId,
    position: TextSize,
) -> Option<Statement> {
    if is_lazy(db, file, scope) {
        return None;
    }
    let module = parsed_module(db, file.python_file(db)).load(db);
    let (range, _) = execution_statement(&module.syntax().body, position)?;
    Some(Statement {
        file: file.file(db),
        start: range.start().to_u32(),
        end: range.end().to_u32(),
    })
}

/// the statement python runs to evaluate `definition`'s region
#[salsa::tracked(returns(copy), heap_size=ruff_memory_usage::heap_size)]
pub(crate) fn definition_statement<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
) -> Option<Statement> {
    let file = definition.program_file(db);
    let module = parsed_module(db, file.python_file(db)).load(db);
    let position = definition.kind(db).target_range(&module).start();
    region_statement(db, file, definition.file_scope(db), position)
}

/// the class statement that makes the class `definition` defines, `None` for one that runs
/// lazily
#[salsa::tracked(returns(copy), heap_size=ruff_memory_usage::heap_size)]
pub(crate) fn class_statement<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
) -> Option<Statement> {
    let file = definition.program_file(db);
    if is_lazy(db, file, definition.file_scope(db)) {
        return None;
    }
    let module = parsed_module(db, file.python_file(db)).load(db);
    let range = definition.kind(db).as_class()?.node(&module).range();
    Some(Statement {
        file: file.file(db),
        start: range.start().to_u32(),
        end: range.end().to_u32(),
    })
}

/// whether python makes the class `inner` defines as it runs the class statement of the class
/// `outer` defines: `inner`'s statement stands in `outer`'s body, nested in other class bodies
/// or blocks at most, and not in a function, which runs only when it is called. so it holds for
/// a model a function makes, and the `Meta` its body defines
#[salsa::tracked(returns(copy), heap_size=ruff_memory_usage::heap_size)]
pub(crate) fn made_while_making<'db>(
    db: &'db dyn Db,
    outer: Definition<'db>,
    inner: Definition<'db>,
) -> bool {
    let file = outer.program_file(db);
    if inner.program_file(db) != file {
        return false;
    }
    let module = parsed_module(db, file.python_file(db)).load(db);
    let (Some(outer_class), Some(inner_class)) =
        (outer.kind(db).as_class(), inner.kind(db).as_class())
    else {
        return false;
    };
    let index = semantic_index(db, file);
    let lazy_scope = |scope: FileScopeId| {
        index
            .ancestor_scopes(scope)
            .find(|(_, scope)| {
                matches!(
                    scope.kind(),
                    ScopeKind::Function | ScopeKind::Lambda | ScopeKind::TypeAlias
                )
            })
            .map(|(scope, _)| scope)
    };
    outer_class
        .node(&module)
        .range()
        .contains_range(inner_class.node(&module).range())
        && lazy_scope(outer.file_scope(db)) == lazy_scope(inner.file_scope(db))
}

/// the path from the body of the module `file` down to its statement that starts at `start`
///
/// a module's statements are the same in every reading of it, so this is keyed by the parse
#[salsa::tracked(returns(deref), heap_size=ruff_memory_usage::heap_size)]
fn statement_path<'db>(db: &'db dyn Db, file: PythonFile<'db>, start: u32) -> Box<[Step]> {
    let module = parsed_module(db, file).load(db);
    path_to(&module.syntax().body, TextSize::new(start))
        .map(|(_, path)| path.into_boxed_slice())
        .unwrap_or_default()
}

/// the end of the statement of the module `file` that starts at `start`
#[salsa::tracked(returns(copy), heap_size=ruff_memory_usage::heap_size)]
fn statement_end<'db>(db: &'db dyn Db, file: PythonFile<'db>, start: u32) -> Option<u32> {
    let module = parsed_module(db, file).load(db);
    path_to(&module.syntax().body, TextSize::new(start)).map(|(range, _)| range.end().to_u32())
}

/// whether python has certainly run all of the statement `earlier` whenever it runs the
/// statement of the same module that starts at `later`
///
/// in the innermost block holding both, the statement holding `earlier` stands before the one
/// holding `later`, or holding `earlier` is the body of a `try` whose `else` holds `later`; and
/// between that and `earlier` there are only blocks python runs to their end once it completes
/// the statement owning them (see [`BlockKind::RunsToEnd`]). a statement in a branch of an `if`
/// the tests may not take, in a `try` body or a handler, a loop, a `with` or a `match` case that
/// the other is outside of may or may not have run
pub(crate) fn certainly_before(
    db: &dyn Db,
    program: Program<'_>,
    earlier: Statement,
    later: u32,
) -> bool {
    if earlier.end > later {
        return false;
    }
    let file = PythonFile::new(db, earlier.file, program.python_version(db));
    let earlier = statement_path(db, file, earlier.start);
    let later = statement_path(db, file, later);
    let Some((depth, (holder, later_holder))) = earlier
        .iter()
        .zip(later.iter())
        .enumerate()
        .find(|(_, (earlier, later))| earlier != later)
    else {
        return false;
    };
    let ordered = holder.owner == later_holder.owner
        && ((holder.block == later_holder.block && holder.index < later_holder.index)
            || (holder.kind == BlockKind::TryBody && later_holder.kind == BlockKind::TryElse));
    ordered
        && earlier
            .iter()
            .skip(depth + 1)
            .all(|step| step.kind == BlockKind::RunsToEnd)
}

/// statements of one module, indexed so that those python has certainly run by any later
/// statement (see [`certainly_before`]) are found without asking each of them
///
/// whether a statement is certainly run by a later one is decided at the first block their
/// paths differ in, which holds the statement's own path step at that depth, and which the later
/// statement's path enters too. so each statement is filed under every block of its path such a
/// decision can be made in, with its index there, and a later statement looks in the blocks of
/// its own path
#[derive(Debug, Clone, Default, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) struct CertainlyRunIndex {
    /// for a block, by its owner and number, the statements filed under it, by their own paths'
    /// indexes in the block
    by_block: FxHashMap<(u32, u32), Box<[Filed]>>,
    /// for a `try`, by its start, the statements filed under its body, which its `else` runs
    /// only after
    by_try_body: FxHashMap<u32, Box<[usize]>>,
}

impl CertainlyRunIndex {
    /// indexes `statements`, all of the module `file`, each with its position among those
    /// indexed
    pub(crate) fn new(
        db: &dyn Db,
        file: PythonFile<'_>,
        statements: impl IntoIterator<Item = (usize, Statement)>,
    ) -> Self {
        let mut by_block: FxHashMap<(u32, u32), Vec<Filed>> = FxHashMap::default();
        let mut by_try_body: FxHashMap<u32, Vec<usize>> = FxHashMap::default();
        for (number, statement) in statements {
            let path = statement_path(db, file, statement.start);
            // the decision may be made at a depth only where every step below it is one of a
            // block run to its end
            let deepest_partial = path
                .iter()
                .rposition(|step| step.kind != BlockKind::RunsToEnd)
                .unwrap_or(0);
            for step in path.iter().skip(deepest_partial) {
                by_block
                    .entry((step.owner, step.block))
                    .or_default()
                    .push(Filed {
                        index: step.index,
                        number,
                    });
                if step.kind == BlockKind::TryBody {
                    by_try_body.entry(step.owner).or_default().push(number);
                }
            }
        }
        let mut by_block: FxHashMap<_, Box<[_]>> = by_block
            .into_iter()
            .map(|(block, mut filed)| {
                filed.sort_unstable();
                (block, filed.into_boxed_slice())
            })
            .collect();
        by_block.shrink_to_fit();
        let mut by_try_body: FxHashMap<_, Box<[_]>> = by_try_body
            .into_iter()
            .map(|(owner, filed)| (owner, filed.into_boxed_slice()))
            .collect();
        by_try_body.shrink_to_fit();
        Self {
            by_block,
            by_try_body,
        }
    }

    /// the indexed statements python has certainly run whenever it runs the statement of the
    /// module `file` that starts at `later`, as their positions among those indexed, in order
    pub(crate) fn run_before(&self, db: &dyn Db, file: PythonFile<'_>, later: u32) -> Vec<usize> {
        let mut run: Vec<usize> = self
            .prefixes(db, file, later)
            .into_iter()
            .flat_map(|(list, length)| (0..length).filter_map(move |at| self.entry(list, at)))
            .collect();
        run.sort_unstable();
        run.dedup();
        run
    }

    /// the indexed statements python has certainly run whenever it runs the statement of the
    /// module `file` that starts at `later`, as the leading parts of lists of the index: those
    /// statements are exactly the ones these hold, each in no more than one of them
    pub(crate) fn prefixes(
        &self,
        db: &dyn Db,
        file: PythonFile<'_>,
        later: u32,
    ) -> Vec<(RunList, usize)> {
        let mut prefixes = Vec::new();
        for step in statement_path(db, file, later) {
            if let Some(filed) = self.by_block.get(&(step.owner, step.block)) {
                let before = filed.partition_point(|filed| filed.index < step.index);
                prefixes.push((RunList::Block(step.owner, step.block), before));
            }
            if step.kind == BlockKind::TryElse
                && let Some(filed) = self.by_try_body.get(&step.owner)
            {
                prefixes.push((RunList::TryBody(step.owner), filed.len()));
            }
        }
        prefixes
    }

    /// the statement at `at` in `list`, as its position among those indexed
    pub(crate) fn entry(&self, list: RunList, at: usize) -> Option<usize> {
        match list {
            RunList::Block(owner, block) => self
                .by_block
                .get(&(owner, block))?
                .get(at)
                .map(|filed| filed.number),
            RunList::TryBody(owner) => self.by_try_body.get(&owner)?.get(at).copied(),
        }
    }
}

/// a statement filed under a block of a [`CertainlyRunIndex`]: its position among those indexed,
/// and the index in the block of the step of its path into the block
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, get_size2::GetSize)]
struct Filed {
    index: u32,
    number: usize,
}

/// a list of a [`CertainlyRunIndex`]: those filed under a block, by its owner and number, or
/// under the body of a `try`, by its start
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) enum RunList {
    Block(u32, u32),
    TryBody(u32),
}

/// the leading `length` entries of a list, as the aligned runs that make them up, each a level
/// and the offset of the run among the runs of that level: a run of level `n` holds `2^n` entries,
/// and there is one for each bit of `length`
pub(crate) fn aligned_runs(length: usize) -> impl Iterator<Item = (u32, usize)> {
    let mut start = 0usize;
    (0..usize::BITS).rev().filter_map(move |level| {
        let size = 1usize << level;
        (length & size != 0).then(|| {
            let run = (level, start >> level);
            start += size;
            run
        })
    })
}

/// the creation reading `definition`'s region is read in
pub(crate) fn definition_reading<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
) -> CreationReading {
    definition_statement(db, definition).map_or(CreationReading::Lazy, Statement::reading)
}

/// the creation reading the standalone `expression` is read in
pub(crate) fn expression_reading<'db>(
    db: &'db dyn Db,
    expression: Expression<'db>,
) -> CreationReading {
    let file = expression.program_file(db);
    let module = parsed_module(db, file.python_file(db)).load(db);
    let position = expression.node_ref(db).node(&module).start();
    region_statement(db, file, expression.scope(db).file_scope_id(db), position)
        .map_or(CreationReading::Lazy, Statement::reading)
}

/// the creation reading the pattern `pattern` is matched in: that of the value it is matched
/// against
pub(crate) fn pattern_reading<'db>(
    db: &'db dyn Db,
    pattern: PatternPredicate<'db>,
) -> CreationReading {
    match pattern.subject(db) {
        PatternSubject::Expression(subject) => expression_reading(db, subject),
        PatternSubject::Binder(binder) => definition_reading(db, binder),
    }
}

/// the environment of the creation reading `reading` of the program `program` reads its files
/// in
pub(crate) fn reading_env<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
    reading: CreationReading,
) -> ProgramEnvironment<'db> {
    ProgramEnvironment::from_program(reading_program(db, program, reading))
}

/// whether `env` is the creation reading of a statement that reads a region whose creation
/// reading is `region` in that reading of its own (see [`reads_in_own_reading`])
///
/// every query of a region that infers a type has a twin that infers it in the region's own
/// creation reading, and a reader holding an environment asks this to tell which of the two it
/// reads
pub(crate) fn reads_own(
    db: &dyn Db,
    env: &ProgramEnvironment<'_>,
    region: impl FnOnce() -> CreationReading,
) -> bool {
    let program = env.program(db);
    match program.creation(db) {
        Some(CreationReading::At { file, offset }) => {
            reads_in_own_reading(db, program, file, offset, region())
        }
        _ => false,
    }
}

/// whether `env` is the creation reading of a statement, in which what an ordinary query caches
/// for a region can't stand in for what this reading reads there
pub(crate) fn is_statement_reading(db: &dyn Db, env: &ProgramEnvironment<'_>) -> bool {
    matches!(
        env.program(db).creation(db),
        Some(CreationReading::At { .. })
    )
}

/// the program `program`'s files are read as in the creation reading `reading`
pub(crate) fn reading_program<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
    reading: CreationReading,
) -> Program<'db> {
    program.with_creation(db, Some(reading))
}

/// whether the `At` reading of the statement at `offset` in `file` reads a region whose reading
/// is `region` in that same reading of its own: one of a statement of the module that ends before
/// it starts, or one it holds, or of a module certainly executed before `file`
///
/// any other region is read as an ordinary query reads it, in the `Lazy` reading. a module may
/// read a later statement of its own, or a module that is not yet executed, through a module
/// object or an import cycle, and nothing of what django adds is known there
pub(crate) fn reads_in_own_reading<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
    file: File,
    offset: u32,
    region: CreationReading,
) -> bool {
    match region {
        CreationReading::At {
            file: region_file,
            offset: region_offset,
        } => {
            if region_file == file {
                let parse = PythonFile::new(db, file, program.python_version(db));
                let span = |start| {
                    statement_end(db, parse, start).map(|end| Statement { file, start, end })
                };
                span(offset)
                    .zip(span(region_offset))
                    .is_some_and(|(reading, region)| reading.may_read(region))
            } else {
                executes_before(db, program, region_file, file)
            }
        }
        CreationReading::Lazy => false,
    }
}

/// the type `definition` binds, as `env` reads it: in a creation reading of a statement, a
/// definition that reading reads in its own creation reading has the type that reading gives it
pub(crate) fn binding_type_in<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    definition: Definition<'db>,
) -> Type<'db> {
    let program = env.program(db);
    if let Some(CreationReading::At { file, offset }) = program.creation(db)
        && reads_in_own_reading(
            db,
            program,
            file,
            offset,
            definition_reading(db, definition),
        )
    {
        return infer_creation_definition_types(db, definition).binding_type(definition);
    }
    binding_type(db, definition)
}

/// whether the module `earlier` is certainly executed before any of `later`'s statements runs:
/// `later` imports it, directly or not, and it imports nothing that imports `later`
///
/// each module of an import cycle may be the first one executed, so none of them is certainly
/// executed before another. the import graph holds what importing a module may execute (see
/// [`module_imports`])
pub(crate) fn executes_before(
    db: &dyn Db,
    program: Program<'_>,
    earlier: File,
    later: File,
) -> bool {
    if earlier == later {
        return false;
    }
    let reach = |file: File| reachable_modules(db, ProgramFile::new(db, file, program));
    reach(later).contains(&earlier) && !reach(earlier).contains(&later)
}

/// the files of the modules importing `file` may execute, directly or through the modules it
/// imports
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
fn reachable_modules<'db>(db: &'db dyn Db, file: ProgramFile<'db>) -> FxHashSet<File> {
    let program = file.program(db);
    let mut reached = FxHashSet::default();
    let mut pending = vec![file.file(db)];
    while let Some(next) = pending.pop() {
        for imported in module_imports(db, ProgramFile::new(db, next, program)) {
            if reached.insert(*imported) {
                pending.push(*imported);
            }
        }
    }
    reached.shrink_to_fit();
    reached
}

/// the files of the modules importing `file` may execute directly: those its import statements
/// name, the submodules a `from` import may name, the packages a dotted name runs on the way,
/// and `builtins`, which every module reads
///
/// only an import statement python runs while it executes the module counts: one in the
/// module's body or a class body, conditional ones included, but not one in a function body,
/// which runs only when the function is called, nor one under `if TYPE_CHECKING:`, which never
/// runs. a package the importing module belongs to is already being imported when the module
/// runs, so importing it again executes nothing
///
/// a vendored typeshed stub imports only other such stubs, so none of them reaches a module of
/// the project: they are not followed
#[salsa::tracked(returns(deref), heap_size=ruff_memory_usage::heap_size)]
fn module_imports<'db>(db: &'db dyn Db, file: ProgramFile<'db>) -> Box<[File]> {
    let physical = file.file(db);
    if physical.path(db).is_vendored_path() {
        return Box::default();
    }
    let resolver_file = file.resolver_file(db);
    let importing = ImportingFile::ResolverFile(resolver_file);
    let module = parsed_module(db, file.python_file(db)).load(db);
    let own_packages: Vec<ModuleName> = file_to_module(db, resolver_file)
        .map(|module| module.name(db).ancestors().collect())
        .unwrap_or_default();

    let mut names = ImportedNames {
        db,
        importing,
        index: semantic_index(db, file),
        names: vec![KnownModule::Builtins.name()],
    };
    names.visit_block(&module.syntax().body, FileScopeId::global());

    let files: FxIndexSet<File> = names
        .names
        .iter()
        .filter(|name| !own_packages.contains(name))
        .filter_map(|name| resolve_module(db, importing, name)?.file(db))
        .filter(|imported| *imported != physical)
        .collect();
    files.into_iter().collect()
}

/// the names of the modules the import statements python runs while it executes a module name
struct ImportedNames<'db> {
    db: &'db dyn Db,
    importing: ImportingFile<'db>,
    index: &'db SemanticIndex<'db>,
    names: Vec<ModuleName>,
}

impl ImportedNames<'_> {
    fn add(&mut self, name: &ModuleName) {
        self.names.extend(name.ancestors());
    }

    fn visit_block(&mut self, block: &[ast::Stmt], scope: FileScopeId) {
        for statement in block {
            self.visit_statement(statement, scope);
        }
    }

    fn visit_statement(&mut self, statement: &ast::Stmt, scope: FileScopeId) {
        if self
            .index
            .is_in_type_checking_block(scope, statement.range())
        {
            return;
        }
        match statement {
            ast::Stmt::Import(import) => {
                for alias in &import.names {
                    if let Some(name) = ModuleName::new(&alias.name) {
                        self.add(&name);
                    }
                }
            }
            ast::Stmt::ImportFrom(import) => {
                if let Ok(name) = ModuleName::from_import_statement(self.db, self.importing, import)
                {
                    self.add(&name);
                    for alias in &import.names {
                        let mut submodule = name.clone();
                        if let Some(member) = ModuleName::new(&alias.name) {
                            submodule.extend(&member);
                            self.names.push(submodule);
                        }
                    }
                }
            }
            ast::Stmt::FunctionDef(_) => {}
            ast::Stmt::ClassDef(class) => {
                let scope = self.index.node_scope(NodeWithScopeRef::Class(class));
                self.visit_block(&class.body, scope);
            }
            _ => {
                for block in blocks(statement) {
                    self.visit_block(block.statements, scope);
                }
            }
        }
    }
}
