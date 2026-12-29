//! what a stopped program is certain to run into: the `raise` it will reach, the call it will not
//! come back from
//!
//! ## why the reachability constraints cannot answer this
//!
//! a constraint says whether *some* path from the start of its scope gets to a place. that is the
//! right question for "will not run", and the wrong one here twice over:
//!
//! - it starts at the top of the scope, so a branch above the stop that only the running program
//!   decided makes everything inside it ambiguous, though the program is standing in it
//! - it joins paths, so the code in an `except` clause, or after a `with` that may swallow an
//!   exception, is as reachable as the code in front of it. "may be reached" and "will be" are the
//!   same answer to it
//!
//! so this walks the other way: forwards, from the statement the program is stopped on, keeping
//! for each piece of code the whole set of ways out of it ([`Exits`]). what follows is certain
//! exactly while that set is nothing but "carries on". the walk decides nothing by itself. which way
//! a condition goes, which `case` matches, whether a call returns and whether a context manager
//! swallows are all asked of the checker, under the same seeded program the rest of the findings
//! are read from, and believed where the running program is known to agree: see [`settled`] for
//! what it holds, and [`lasting`] for what type it is of
//!
//! ## what is taken for granted
//!
//! what the checker takes for granted everywhere: a call that is not known never to return does
//! return, and an ordinary operation succeeds. without that nothing past the first call could be
//! said. it is given up where the source or the observations say otherwise:
//!
//! - in a `try` with `except` clauses, or in a `with` that may swallow, whoever wrote it expects
//!   something in it to fail, so anything there that can raise leaves what follows it open. what
//!   comes after the statement is reached again, as an exception that nothing around the `try`
//!   catches is one nobody expects, like that of an operation outside of any
//! - an operation the checker finds an error in, such as `user.name` where `user` was seen to be
//!   `None`, is one that is about to fail, and so it is where a comment or a setting hides the
//!   error
//! - a `for` ends, as a call returns, but a `while` whose condition is not decided may not
//! - a generator that yields may never be resumed

mod lasting;
mod settled;

use std::collections::BTreeSet;

use bitflags::bitflags;
use ruff_db::parsed::{ParsedModuleRef, parsed_module};
use ruff_db::source::{line_index, source_text};
use ruff_python_ast::helpers::is_optional_chain_link;
use ruff_python_ast::visitor::source_order::{self, SourceOrderVisitor};
use ruff_python_ast::{self as ast, Expr, Stmt};
use ruff_source_file::OneIndexed;
use ruff_text_size::{Ranged, TextRange, TextSize};
use rustc_hash::FxHashMap;
use ty_python_core::evaluation_order::for_each_certain_child;
use ty_python_core::predicate::{PatternPredicate, PatternSubject, PredicateNode};
use ty_python_core::scope::ScopeId;
use ty_python_core::{EvaluationMode, Program, ProgramFile, Truthiness, semantic_index};

use self::settled::is_identity_test;
use crate::Db;
use crate::assumed::{body_contains, stop_offset};
use crate::reachability::{analyze_pattern_predicate, is_non_terminal_call};
use crate::semantic_model::{HasType, SemanticModel};
use crate::types::context::ProgramEnvironment;
use crate::types::context_manager::ExceptionSuppression;
use crate::types::exceptions::{
    CallSolution, call_exceptions, constructed_exception, constructs_certainly, handler_catches,
    manager_may_swallow,
};
use crate::types::function::{FunctionType, KnownFunction, OverloadLiteral};
use crate::types::infer::infer_scope_types;
use crate::types::{KnownClass, KnownInstanceType, Type, TypeContext, inferred_diagnostics};

/// a place the program is certain to reach and not to get past
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ending {
    /// the `raise` or `assert` statement, or the call
    pub range: TextRange,
    /// how it ends
    pub kind: EndingKind,
}

/// how control ends at an [`Ending`]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EndingKind {
    /// a `raise` statement, which names its exception itself
    Raise,
    /// an `assert`, or a call, that raises this
    Raises(String),
    /// a call that does not come back, for a reason that is not known
    NeverReturns,
}

/// the endings the program stopped at `stop` in `seeded` is certain to reach, in source order
///
/// `unseeded` is the same file without the observations, see [`super::data_flow()`]
pub(super) fn endings_ahead<'db>(
    db: &'db dyn Db,
    seeded: ProgramFile<'db>,
    unseeded: ProgramFile<'db>,
    stop: TextSize,
) -> Vec<Ending> {
    let parsed = parsed_module(db, seeded.python_file(db)).load(db);
    if may_be_in_a_frame_of_its_own(db, seeded, &parsed, stop) {
        return Vec::new();
    }
    let failing = failing_operations(db, seeded);
    let mut walker = Walker::new(db, seeded, unseeded, &parsed, failing, seeded.program(db));
    walker.stop = Some(stop);
    walker.resume_suite(parsed.suite(), stop);

    let mut found = walker.found;
    found.retain(|ending| ending.range.start() >= stop);
    found.sort_by_key(|ending| (ending.range.start(), ending.range.end()));
    found
}

/// each operation of `file`, which the program is stopped in, that the checker finds to fail
///
/// that it says so without the observations too is no reason to leave one out. `x + 1` is an error
/// for an `x` that may be `None`, and about to raise once `x` is seen to be
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
fn failing_operations<'db>(db: &'db dyn Db, file: ProgramFile<'db>) -> Box<[TextRange]> {
    inferred_diagnostics(db, file).failing_operations().into()
}

/// whether a program stopped on the line of `stop` may be running code written on that line whose
/// frame is not that of the code around it: `callbacks.append(lambda: 1)`, or `def one(): return 1`
///
/// a debugger names a line, which does not say whether the function is being made or has been
/// called, and in the second case nothing around it is about to run
fn may_be_in_a_frame_of_its_own(
    db: &dyn Db,
    file: ProgramFile<'_>,
    parsed: &ParsedModuleRef,
    stop: TextSize,
) -> bool {
    struct Finder {
        line: TextRange,
        found: bool,
    }
    impl Finder {
        fn is_on_line(&self, range: TextRange) -> bool {
            range.start() < self.line.end() && self.line.start() < range.end()
        }
    }
    impl<'a> SourceOrderVisitor<'a> for Finder {
        fn visit_stmt(&mut self, stmt: &'a Stmt) {
            if self.found || !self.is_on_line(stmt.range()) {
                return;
            }
            match stmt {
                // a stop at the start of a line of the body is in the body
                Stmt::FunctionDef(node) => {
                    self.found |= node.body.first().is_some_and(|first| {
                        first.start() > self.line.start() && self.is_on_line(first.range())
                    });
                }
                Stmt::TypeAlias(node) => self.found |= self.is_on_line(node.value.range()),
                _ => {}
            }
            source_order::walk_stmt(self, stmt);
        }

        fn visit_expr(&mut self, expr: &'a Expr) {
            if self.found || !self.is_on_line(expr.range()) {
                return;
            }
            self.found |= match expr {
                Expr::Lambda(node) => self.is_on_line(node.body.range()),
                Expr::Generator(_) => true,
                _ => false,
            };
            source_order::walk_expr(self, expr);
        }
    }

    let source_file = file.file(db);
    let line = line_index(db, source_file).line_index(stop);
    let end = line_index(db, source_file).line_end(line, &source_text(db, source_file));
    let mut finder = Finder {
        line: TextRange::new(stop, end.max(stop)),
        found: false,
    };
    finder.visit_body(parsed.suite());
    finder.found
}

/// each operation in the body whose scope is `body` that the checker finds to fail
///
/// the program `body` is read in has to be one a debugger is stopped in, as nothing is recorded
/// for any other
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
fn failing_operations_of_body<'db>(db: &'db dyn Db, body: ScopeId<'db>) -> Box<[TextRange]> {
    let index = semantic_index(db, body.program_file(db));
    let function = body.file_scope_id(db);
    index
        .scope_ids()
        .filter(|scope| !scope.accepts_type_context(db))
        .filter(|scope| {
            index
                .ancestor_scopes(scope.file_scope_id(db))
                .any(|(ancestor, _)| ancestor == function)
        })
        .filter_map(|scope| infer_scope_types(db, scope, TypeContext::default()).diagnostics())
        .flat_map(|diagnostics| diagnostics.failing_operations().iter().copied())
        .collect()
}

/// how a call to a function that never returns can end, read off its body
#[derive(Debug, Clone, Copy, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is an answer of its own to how the call can end"
)]
struct CallEnd {
    /// it may come back after all, as `if TYPE_CHECKING: raise` does
    may_return: bool,
    /// something in it is about to fail, or is not understood, before it gets to its end
    is_open: bool,
    may_hang: bool,
    /// it ends in an exception that the exception set of the function names
    raises_a_known_exception: bool,
}

/// how a call to `overload` ends, whose body is visible and which the checker says never returns
///
/// a function that never returns may also run forever, and a set inferred from a body leaves out
/// what a callee without a `raises` clause raises. so for the exception to be known the body has
/// to end in a `raise`, or in a call this holds of, on every way through it. a written clause is
/// believed about what it names, and only code that may not end speaks against it
///
/// `stopped` is the program the debugger is stopped in, whose reading of the body says which
/// operations in it fail. everything else is read off the program `overload` belongs to
#[salsa::tracked(
    returns(copy),
    cycle_initial = |_, _, _, _, _, _| CallEnd {
        may_return: false,
        is_open: false,
        may_hang: true,
        raises_a_known_exception: false,
    },
    heap_size = ruff_memory_usage::heap_size,
)]
fn call_end_of_body<'db>(
    db: &'db dyn Db,
    overload: OverloadLiteral<'db>,
    is_declared: bool,
    stopped: Program<'db>,
) -> CallEnd {
    let file = overload.program_file(db);
    let parsed = parsed_module(db, file.python_file(db)).load(db);
    let node = overload.node(db, overload.file(db), &parsed);
    let stopped_file = ProgramFile::new(db, overload.file(db), stopped);
    let body = overload
        .body_scope(db)
        .file_scope_id(db)
        .to_scope_id(db, stopped_file);
    let failing = failing_operations_of_body(db, body);
    let mut walker = Walker::new(db, file, file, &parsed, failing, stopped);
    let ends = walker.suite(&node.body, false);
    let may_hang = ends.contains(Exits::HANG);
    let is_open = ends.contains(Exits::OPEN);
    // which operations fail was read under what one frame of this function holds, and another
    // call to it may fail elsewhere
    let is_stopped_in = stopped.assumptions(db).is_some_and(|assumptions| {
        assumptions.file(db) == overload.file(db)
            && OneIndexed::new(assumptions.line(db) as usize).is_some_and(|line| {
                node.range()
                    .contains(stop_offset(db, overload.file(db), line))
            })
    });
    CallEnd {
        may_return: ends.intersects(Exits::NEXT | Exits::RETURN),
        is_open,
        may_hang,
        raises_a_known_exception: !is_stopped_in
            && if is_declared {
                !may_hang && !is_open
            } else {
                ends == Exits::RAISE
            },
    }
}

bitflags! {
    /// the ways control may leave a piece of code
    ///
    /// one flag alone is a certainty: `NEXT` is code the program gets to the end of
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct Exits: u16 {
        /// carries on with what comes after
        const NEXT = 1 << 0;
        const BREAK = 1 << 1;
        const CONTINUE = 1 << 2;
        const RETURN = 1 << 3;
        /// raises an exception whose type is known
        const RAISE = 1 << 4;
        /// raises, and what is not known: a bare `raise`, or a value of an unknown type
        const UNKNOWN_RAISE = 1 << 5;
        /// a call that never returns, which may raise, run forever, or end the process
        const NEVER = 1 << 6;
        /// may stay in a loop, or suspended, forever
        const HANG = 1 << 7;
        /// an ordinary operation fails where something is there to catch it
        const THROW = 1 << 8;
        /// nothing is known about what happens
        const OPEN = 1 << 9;
    }
}

impl Exits {
    const RAISES: Self = Self::RAISE.union(Self::UNKNOWN_RAISE);
    /// the ways out a handler or a context manager may stop
    const CATCHABLE: Self = Self::RAISES.union(Self::NEVER).union(Self::THROW);
    /// the ways out a `finally` clause is not certain to run after
    const SKIPS_FINALLY: Self = Self::NEVER.union(Self::HANG).union(Self::OPEN);

    fn when(self, holds: bool) -> Self {
        if holds { self } else { Self::empty() }
    }
}

/// what a `raise` raises
#[derive(Clone, Copy)]
enum Raised<'db> {
    /// an instance of exactly this class, and nothing can go wrong in making it
    Exactly(Type<'db>),
    /// an exception of the type the checker gives it
    SomeException,
    Unknown,
}

/// a run of code evaluated in order
struct Sequence {
    exits: Exits,
    certain: bool,
}

impl Sequence {
    fn new(certain: bool) -> Self {
        Self {
            exits: Exits::NEXT,
            certain,
        }
    }

    /// whether what comes next is reached at all, and if so, whether it certainly is
    fn next(&self) -> Option<bool> {
        self.exits
            .contains(Exits::NEXT)
            .then(|| self.certain && self.exits == Exits::NEXT)
    }

    fn then(&mut self, exits: Exits) {
        self.exits = (self.exits - Exits::NEXT) | exits;
    }
}

/// what is known of the value an assignment gave its target, when it did
#[derive(Clone, Copy)]
struct Assigned {
    /// its value was [settled](Walker::is_settled)
    is_settled: bool,
    /// it was of the type the checker says, see [`Walker::holds`]
    holds: bool,
}

struct Walker<'a, 'db> {
    db: &'db dyn Db,
    env: ProgramEnvironment<'db>,
    file: ProgramFile<'db>,
    parsed: &'a ParsedModuleRef,
    model: SemanticModel<'db>,
    unseeded: SemanticModel<'db>,
    failing: &'a [TextRange],
    /// the program the debugger is stopped in, which `file` need not be read in
    stopped: Program<'db>,
    stop: Option<TextSize>,
    /// whether a `try` or a `with` around the code may stop an exception it raises
    guarded: bool,
    /// what the last ending raised, where that is certain and known well enough to say which
    /// handler takes it
    raised: Option<Type<'db>>,
    /// whether code this does not follow may have run since the stop
    disturbed: bool,
    /// what is known of each assignment gone through so far, by where its target starts
    assigned: FxHashMap<TextSize, Assigned>,
    found: Vec<Ending>,
}

impl<'a, 'db> Walker<'a, 'db> {
    fn new(
        db: &'db dyn Db,
        file: ProgramFile<'db>,
        unseeded: ProgramFile<'db>,
        parsed: &'a ParsedModuleRef,
        failing: &'a [TextRange],
        stopped: Program<'db>,
    ) -> Self {
        Self {
            db,
            env: ProgramEnvironment::from_file(file),
            file,
            parsed,
            model: SemanticModel::new(db, file),
            unseeded: SemanticModel::new(db, unseeded),
            failing,
            stopped,
            stop: None,
            guarded: false,
            raised: None,
            disturbed: false,
            assigned: FxHashMap::default(),
            found: Vec::new(),
        }
    }

    fn report(&mut self, certain: bool, range: TextRange, kind: EndingKind) {
        if certain {
            self.found.push(Ending { range, kind });
        }
    }

    /// what an operation that can raise adds to the ways out
    ///
    /// one that can raise is one that may run code of its own, and so change what is not private
    /// to the code around it
    fn throws(&mut self, can_raise: bool) -> Exits {
        self.disturbed |= can_raise;
        self.may_be_missing(can_raise)
    }

    /// what looking up something that may not be there adds to the ways out
    ///
    /// that runs no code, so nothing can have changed
    fn may_be_missing(&self, is_missing: bool) -> Exits {
        Exits::NEXT | Exits::THROW.when(is_missing && self.guarded)
    }

    fn with_guard<T>(&mut self, guards: bool, walk: impl FnOnce(&mut Self) -> T) -> T {
        let outer = self.guarded;
        self.guarded |= guards;
        let result = walk(self);
        self.guarded = outer;
        result
    }

    // ---- from the stop outwards

    /// the ways out of `suite` for a program stopped at `stop`, which is in it
    fn resume_suite(&mut self, suite: &[Stmt], stop: TextSize) -> Exits {
        let Some(index) = suite.iter().position(|stmt| stmt.end() > stop) else {
            return Exits::NEXT;
        };
        let stopped_in = &suite[index];
        let mut sequence = Sequence::new(true);
        sequence.then(if stopped_in.start() < stop {
            self.resume_stmt(stopped_in, stop)
        } else {
            self.stmt(stopped_in, true)
        });
        self.rest(&suite[index + 1..], &mut sequence);
        sequence.exits
    }

    /// the ways out of `stmt` for a program stopped at `stop`, which is past its start
    fn resume_stmt(&mut self, stmt: &Stmt, stop: TextSize) -> Exits {
        let on_header = |body: &[Stmt]| body.first().is_none_or(|first| stop < first.start());
        match stmt {
            // the frame the program is in is the whole of what its state says anything about
            Stmt::FunctionDef(ast::StmtFunctionDef { body, .. })
            | Stmt::ClassDef(ast::StmtClassDef { body, .. })
                if body_contains(body, stop) =>
            {
                let outer = std::mem::take(&mut self.guarded);
                self.resume_suite(body, stop);
                self.guarded = outer;
                Exits::OPEN
            }
            Stmt::If(node) => {
                if body_contains(&node.body, stop) {
                    return self.resume_suite(&node.body, stop);
                }
                if on_header(&node.body) {
                    return self.stmt(stmt, true);
                }
                for (index, clause) in node.elif_else_clauses.iter().enumerate() {
                    if body_contains(&clause.body, stop) {
                        return self.resume_suite(&clause.body, stop);
                    }
                    if clause.range().contains(stop) && on_header(&clause.body) {
                        return self.clauses(&node.elif_else_clauses[index..], true);
                    }
                }
                Exits::OPEN
            }
            Stmt::For(ast::StmtFor { body, orelse, .. })
            | Stmt::While(ast::StmtWhile { body, orelse, .. }) => {
                if body_contains(body, stop) {
                    let rest = self.resume_suite(body, stop);
                    let again = if rest.intersects(Exits::NEXT | Exits::CONTINUE) {
                        self.stmt(stmt, false)
                    } else {
                        Exits::empty()
                    };
                    return Self::out_of_loop(rest) | again;
                }
                if body_contains(orelse, stop) {
                    return self.resume_suite(orelse, stop);
                }
                if on_header(body) {
                    return self.stmt(stmt, true);
                }
                Exits::OPEN
            }
            Stmt::With(node) => {
                if body_contains(&node.body, stop) {
                    let swallows = node
                        .items
                        .iter()
                        .any(|item| self.may_swallow(&item.context_expr, node.is_async));
                    let body =
                        self.with_guard(swallows, |walker| walker.resume_suite(&node.body, stop));
                    let never_exits = node
                        .items
                        .iter()
                        .any(|item| self.never_exits(&item.context_expr, node.is_async));
                    return self.out_of_with(body, swallows, never_exits);
                }
                self.stmt(stmt, true)
            }
            Stmt::Try(node) => {
                if body_contains(&node.body, stop) {
                    let body = self.with_guard(!node.handlers.is_empty(), |walker| {
                        walker.resume_suite(&node.body, stop)
                    });
                    return self.after_try_body(node, body, true);
                }
                if on_header(&node.body) {
                    return self.stmt(stmt, true);
                }
                for handler in &node.handlers {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    if body_contains(&handler.body, stop) {
                        let mut exits = self.resume_suite(&handler.body, stop);
                        // the other `except*` clauses take their share of the group after this one
                        exits |= Exits::OPEN.when(node.is_star);
                        return self.finally(node, exits, true);
                    }
                }
                if body_contains(&node.orelse, stop) {
                    let exits = self.resume_suite(&node.orelse, stop);
                    return self.finally(node, exits, true);
                }
                if body_contains(&node.finalbody, stop) {
                    let exits = self.resume_suite(&node.finalbody, stop);
                    // at its end a `finally` goes on with whatever it interrupted
                    return (exits - Exits::NEXT) | Exits::OPEN.when(exits.contains(Exits::NEXT));
                }
                Exits::OPEN
            }
            Stmt::Match(node) => {
                for (index, case) in node.cases.iter().enumerate() {
                    if body_contains(&case.body, stop) {
                        return self.resume_suite(&case.body, stop);
                    }
                    if case.range().contains(stop) && on_header(&case.body) {
                        return self.cases(node, index, true);
                    }
                }
                if node.cases.first().is_none_or(|case| stop < case.start()) {
                    return self.stmt(stmt, true);
                }
                Exits::OPEN
            }
            Stmt::Let(node) if body_contains(&node.orelse, stop) => {
                self.resume_suite(&node.orelse, stop)
            }
            // a stop inside a statement expression is part of the way through a statement that
            // is itself part of the way through
            _ if contains_statement_expression(stmt) => Exits::OPEN,
            _ => self.stmt(stmt, true),
        }
    }

    // ---- statements

    /// the ways out of `suite`, entered at its start
    fn suite(&mut self, suite: &[Stmt], certain: bool) -> Exits {
        let mut sequence = Sequence::new(certain);
        self.rest(suite, &mut sequence);
        sequence.exits
    }

    fn rest(&mut self, suite: &[Stmt], sequence: &mut Sequence) {
        for stmt in suite {
            let Some(certain) = sequence.next() else {
                return;
            };
            let exits = self.stmt(stmt, certain);
            sequence.then(exits);
        }
    }

    fn stmt(&mut self, stmt: &Stmt, certain: bool) -> Exits {
        match stmt {
            Stmt::Expr(node) => self.root(&node.value, certain),
            Stmt::Assign(node) => {
                let mut sequence = self.roots(
                    node.decorator_list
                        .iter()
                        .map(|decorator| &decorator.expression)
                        .chain([&*node.value]),
                    certain,
                );
                let converts = !self.model.statement_conversions(stmt).is_empty();
                let is_plain = node.decorator_list.is_empty() && !converts;
                if sequence.next().is_some() {
                    sequence.then(self.conversions(converts));
                }
                for target in &node.targets {
                    self.assign(target, is_plain.then_some(&*node.value));
                    self.store(target, &mut sequence);
                }
                if !node.decorator_list.is_empty() && sequence.next().is_some() {
                    sequence.then(self.throws(true));
                }
                sequence.exits
            }
            Stmt::AugAssign(node) => {
                let mut sequence = self.roots([&*node.target, &*node.value], certain);
                let is_settled = [&node.target, &node.value].into_iter().all(|operand| {
                    self.is_plain_number_or_text(operand) && self.is_settled(operand)
                });
                self.assigned
                    .entry(node.target.start())
                    .and_modify(|earlier| {
                        earlier.is_settled &= is_settled;
                        earlier.holds &= is_settled;
                    })
                    .or_insert(Assigned {
                        is_settled,
                        holds: is_settled,
                    });
                if sequence.next().is_some() {
                    let failed = self.fails(node.range());
                    sequence.then(self.throws(true) | Exits::OPEN.when(failed));
                }
                sequence.exits
            }
            Stmt::AnnAssign(node) => {
                let mut sequence = self.roots(
                    node.decorator_list
                        .iter()
                        .map(|decorator| &decorator.expression)
                        .chain(node.value.as_deref()),
                    certain,
                );
                let converts = !self.model.statement_conversions(stmt).is_empty();
                let is_plain = node.decorator_list.is_empty() && !converts;
                if sequence.next().is_some() {
                    sequence.then(self.conversions(converts));
                }
                if let Some(value) = &node.value {
                    self.assign(&node.target, is_plain.then_some(&**value));
                }
                self.store(&node.target, &mut sequence);
                // the annotation of a local is not evaluated, and that of anything else may be
                let is_local = semantic_index(self.db, self.file)
                    .try_expression_scope_id(&ast::ExprRef::from(&*node.target))
                    .is_some_and(|scope| {
                        scope
                            .to_scope_id(self.db, self.file)
                            .scope(self.db)
                            .kind()
                            .is_function_like()
                    });
                let failed = !is_local && self.fails(node.range());
                sequence.exits | Exits::OPEN.when(failed)
            }
            Stmt::Delete(node) => {
                let mut sequence = self.roots(&node.targets, certain);
                if sequence.next().is_some() {
                    sequence.then(self.throws(true));
                }
                sequence.exits
            }
            Stmt::Return(node) => {
                let exits = self.jump(node.value.as_deref(), Exits::RETURN, certain);
                let converts = !self.model.statement_conversions(stmt).is_empty();
                exits | (self.conversions(converts) - Exits::NEXT)
            }
            Stmt::Break(node) => self.jump(node.value.as_deref(), Exits::BREAK, certain),
            Stmt::Continue(_) => Exits::CONTINUE,
            Stmt::Raise(node) => self.raise(node, certain),
            Stmt::Assert(node) => self.assert(node, certain),
            Stmt::If(node) => self.branch(
                &node.test,
                node.pattern.as_deref(),
                &node.body,
                &node.elif_else_clauses,
                certain,
            ),
            Stmt::Let(node) => {
                let mut sequence = Sequence::new(certain);
                sequence.then(self.root(&node.value, certain));
                let Some(certain) = sequence.next() else {
                    return sequence.exits;
                };
                let matches = if node.orelse.is_empty() {
                    Truthiness::AlwaysTrue
                } else {
                    self.pattern_matches(&node.value, &node.pattern)
                };
                if self.fails(node.pattern.range()) {
                    sequence.then(Exits::NEXT | Exits::OPEN);
                }
                let certain = certain && sequence.exits == Exits::NEXT;
                sequence.then(match matches {
                    Truthiness::AlwaysTrue => self.throws(true),
                    Truthiness::AlwaysFalse => self.suite(&node.orelse, certain),
                    Truthiness::Ambiguous => self.suite(&node.orelse, false) | self.throws(true),
                    Truthiness::Uninhabited => Exits::OPEN,
                });
                sequence.exits
            }
            Stmt::For(node) => self.for_(node, certain),
            Stmt::While(node) => self.while_(node, certain),
            Stmt::With(node) => self.with(node, certain),
            Stmt::Match(node) => {
                let mut sequence = Sequence::new(certain);
                sequence.then(self.root(&node.subject, certain));
                if let Some(certain) = sequence.next() {
                    sequence.then(self.cases(node, 0, certain));
                }
                sequence.exits
            }
            Stmt::Try(node) => {
                let body = self.with_guard(!node.handlers.is_empty(), |walker| {
                    walker.suite(&node.body, certain)
                });
                self.after_try_body(node, body, certain)
            }
            // the block is handed to a call, which runs it or not
            Stmt::FunctionDef(node) if node.is_trailing_lambda => Exits::OPEN,
            Stmt::FunctionDef(node) => {
                // basedpython works a default out on each call
                let defaults_are_deferred = self
                    .file
                    .file(self.db)
                    .source_type(self.db)
                    .is_basedpython();
                let mut sequence = self.roots(
                    node.decorator_list
                        .iter()
                        .map(|decorator| &decorator.expression)
                        .chain(
                            node.parameters
                                .iter_non_variadic_params()
                                .filter_map(|parameter| parameter.default())
                                .filter(|_| !defaults_are_deferred),
                        ),
                    certain,
                );
                if sequence.next().is_some() {
                    // a default, an annotation or a decorator may be what fails
                    let failed = self.header_fails(stmt, &node.body);
                    // an annotation is evaluated too, before python 3.14
                    let has_annotations = node.returns.is_some()
                        || node
                            .parameters
                            .iter()
                            .any(|parameter| parameter.annotation().is_some());
                    sequence.then(
                        self.throws(!node.decorator_list.is_empty())
                            | self.may_be_missing(has_annotations)
                            | Exits::OPEN.when(failed),
                    );
                }
                sequence.exits
            }
            Stmt::ClassDef(node) => {
                let mut sequence = self.roots(
                    node.decorator_list
                        .iter()
                        .map(|decorator| &decorator.expression)
                        .chain(node.arguments.iter().flat_map(|arguments| {
                            arguments
                                .args
                                .iter()
                                .chain(arguments.keywords.iter().map(|keyword| &keyword.value))
                        })),
                    certain,
                );
                // the body does run here, in a frame of its own that nothing was observed in
                if sequence.next().is_some() {
                    sequence.then(self.suite(&node.body, false));
                }
                if sequence.next().is_some() {
                    let failed = self.header_fails(stmt, &node.body);
                    sequence.then(self.throws(true) | Exits::OPEN.when(failed));
                }
                sequence.exits
            }
            Stmt::Import(_) | Stmt::ImportFrom(_) | Stmt::IpyEscapeCommand(_) => {
                let failed = self.fails(stmt.range());
                self.throws(true) | Exits::OPEN.when(failed)
            }
            Stmt::TypeAlias(_) | Stmt::Global(_) | Stmt::Nonlocal(_) | Stmt::Pass(_) => Exits::NEXT,
        }
    }

    fn jump(&mut self, value: Option<&Expr>, jump: Exits, certain: bool) -> Exits {
        let mut sequence = self.roots(value, certain);
        if sequence.next().is_some() {
            sequence.then(jump);
        }
        sequence.exits
    }

    /// notes that `target` was assigned `value`, where that is all the assignment does
    ///
    /// one that is gone through again, for a later iteration of a loop, is known if each was
    fn assign(&mut self, target: &Expr, value: Option<&Expr>) {
        let assigned = Assigned {
            is_settled: value.is_some_and(|value| self.is_settled(value)),
            holds: value.is_some_and(|value| self.holds(value)),
        };
        self.assigned
            .entry(target.start())
            .and_modify(|earlier| {
                earlier.is_settled &= assigned.is_settled;
                earlier.holds &= assigned.holds;
            })
            .or_insert(assigned);
    }

    /// what the conversions basedpython writes into a statement or a call add to the ways out
    ///
    /// `let id: UserId = text` calls `UserId.__from__(text)`. nobody wrote that call, so unlike
    /// one in the source it is not taken to return
    fn conversions(&mut self, are_any: bool) -> Exits {
        self.disturbed |= are_any;
        Exits::NEXT | Exits::OPEN.when(are_any)
    }

    /// stores into `target`, an expression of which only a bare name runs nothing
    fn store(&mut self, target: &Expr, sequence: &mut Sequence) {
        if target.is_name_expr() {
            return;
        }
        if let Some(certain) = sequence.next() {
            sequence.then(self.root(target, certain));
        }
        if sequence.next().is_some() {
            sequence.then(self.throws(true));
        }
    }

    fn raise(&mut self, node: &ast::StmtRaise, certain: bool) -> Exits {
        let mut sequence = self.roots(
            node.exc.iter().chain(&node.cause).map(|expr| &**expr),
            certain,
        );
        // an exception raised by working out what to raise is raised by this statement too
        let raises = (Exits::NEXT | Exits::THROW).contains(sequence.exits);
        if !sequence.exits.contains(Exits::NEXT) {
            return sequence.exits;
        }
        self.report(certain && raises, node.range(), EndingKind::Raise);

        let raised = node.exc.as_deref().map(|raised| self.raised_by(raised));
        // `raise error from cause` raises something else where `cause` cannot be one
        let has_a_cause = node.cause.as_deref().is_none_or(|cause| {
            cause.is_none_literal_expr() || !matches!(self.raised_by(cause), Raised::Unknown)
        });
        self.disturbed = true;
        let is_only_way_out = certain && has_a_cause && sequence.exits == Exits::NEXT;
        self.raised = match raised {
            Some(Raised::Exactly(exception)) if is_only_way_out => Some(exception),
            _ => None,
        };
        sequence.then(match raised {
            Some(Raised::Exactly(_) | Raised::SomeException) if has_a_cause => Exits::RAISE,
            _ => Exits::UNKNOWN_RAISE,
        });
        sequence.exits
    }

    /// what `raise <exception>` raises
    fn raised_by(&self, exception: &Expr) -> Raised<'db> {
        let Some((_, class)) = self.made_class(exception) else {
            let is_exception = self
                .lasting_type(exception)
                .is_some_and(|ty| self.is_exception(ty));
            return if is_exception {
                Raised::SomeException
            } else {
                Raised::Unknown
            };
        };
        let arguments = exception.as_call_expr().map(|call| &call.arguments);
        match self.exact_exception(exception) {
            Some(exact) if constructs_certainly(self.db, &self.env, class, arguments) => {
                Raised::Exactly(exact)
            }
            // a constructor written in the source is taken not to fail, as any call is
            Some(_) => Raised::SomeException,
            None => Raised::Unknown,
        }
    }

    /// the class `exception` is, or makes an instance of
    fn made_class<'e>(&self, exception: &'e Expr) -> Option<(&'e Expr, Type<'db>)> {
        let class = match exception {
            Expr::Call(call) => &*call.func,
            exception => exception,
        };
        let ty = class.inferred_type(&self.model)?;
        ty.is_class_literal().then_some((class, ty))
    }

    /// the exception `exception` is or makes, where that is known to be exactly it
    fn exact_exception(&self, exception: &Expr) -> Option<Type<'db>> {
        let (class, ty) = self.made_class(exception)?;
        if !self.is_sole_definition(class) {
            return None;
        }
        let arguments = exception.as_call_expr().map(|call| &call.arguments);
        constructed_exception(self.db, &self.env, ty, arguments)
    }

    fn assert(&mut self, node: &ast::StmtAssert, certain: bool) -> Exits {
        let mut sequence = Sequence::new(certain);
        sequence.then(self.root(&node.test, certain));
        let Some(certain) = sequence.next() else {
            return sequence.exits;
        };
        let truth = self.truth(&node.test);
        let fails = match truth {
            Truthiness::AlwaysTrue => {
                return sequence.exits;
            }
            Truthiness::AlwaysFalse => certain,
            Truthiness::Ambiguous => false,
            Truthiness::Uninhabited => {
                sequence.then(Exits::OPEN);
                return sequence.exits;
            }
        };
        let mut message = self.roots(node.msg.as_deref(), fails);
        // where the message may fail to be worked out, that is what the statement raises
        self.report(
            fails && message.exits == Exits::NEXT,
            node.range(),
            EndingKind::Raises("AssertionError".to_string()),
        );
        if message.exits.contains(Exits::NEXT) {
            self.raised = (fails && message.exits == Exits::NEXT)
                .then(|| KnownClass::AssertionError.to_class_literal(self.db, &self.env))
                .and_then(|class| constructed_exception(self.db, &self.env, class, None));
            message.then(Exits::RAISE);
        }
        sequence.then(message.exits | self.throws(true).when(truth.is_ambiguous()));
        sequence.exits
    }

    /// an `if`, or what is left of one from an `elif` on
    fn branch(
        &mut self,
        test: &Expr,
        pattern: Option<&ast::Pattern>,
        body: &[Stmt],
        clauses: &[ast::ElifElseClause],
        certain: bool,
    ) -> Exits {
        let mut sequence = Sequence::new(certain);
        sequence.then(self.root(test, certain));
        let Some(certain) = sequence.next() else {
            return sequence.exits;
        };
        let truth = match pattern {
            Some(pattern) => self.pattern_matches(test, pattern),
            None => self.truth(test),
        };
        sequence.then(match truth {
            Truthiness::AlwaysTrue => self.suite(body, certain),
            Truthiness::AlwaysFalse => self.clauses(clauses, certain),
            Truthiness::Ambiguous => {
                let undecided = self.truth_test_throws(test, pattern.is_some());
                self.suite(body, false) | self.clauses(clauses, false) | undecided
            }
            Truthiness::Uninhabited => Exits::OPEN,
        });
        sequence.exits
    }

    fn clauses(&mut self, clauses: &[ast::ElifElseClause], certain: bool) -> Exits {
        match clauses {
            [] => Exits::NEXT,
            [clause, rest @ ..] => match &clause.test {
                Some(test) => {
                    self.branch(test, clause.pattern.as_deref(), &clause.body, rest, certain)
                }
                None => self.suite(&clause.body, certain),
            },
        }
    }

    /// the ways out of the cases of `node` from the one at `first` on, once those before it failed
    fn cases(&mut self, node: &ast::StmtMatch, first: usize, certain: bool) -> Exits {
        let mut patterns: Vec<PatternPredicate<'db>> = std::iter::successors(
            semantic_index(self.db, self.file).last_match_pattern(&*node.subject),
            |pattern| pattern.previous_predicate(self.db),
        )
        .collect();
        patterns.reverse();

        let mut exits = Exits::empty();
        // whether every case so far is known not to have matched
        let mut decided = certain;
        for (index, case) in node.cases.iter().enumerate().skip(first) {
            // python may fail in trying a pattern, before it knows whether the pattern matches
            if self.fails(case.pattern.range()) {
                exits |= Exits::OPEN;
                decided = false;
            }
            let pattern = patterns
                .get(index)
                .filter(|_| patterns.len() == node.cases.len())
                .map_or(Truthiness::Ambiguous, |predicate| {
                    self.pattern_truth(*predicate, &node.subject, &case.pattern)
                });
            match pattern {
                Truthiness::AlwaysFalse => continue,
                Truthiness::Uninhabited => return exits | Exits::OPEN,
                Truthiness::AlwaysTrue | Truthiness::Ambiguous => {}
            }
            let guard = match &case.guard {
                Some(guard) => {
                    exits |= self.root(guard, false) - Exits::NEXT;
                    match self.truth(guard) {
                        Truthiness::AlwaysFalse => continue,
                        guard => guard,
                    }
                }
                None => Truthiness::AlwaysTrue,
            };
            let matches = pattern == Truthiness::AlwaysTrue && guard == Truthiness::AlwaysTrue;
            exits |= self.suite(&case.body, decided && matches && exits.is_empty());
            if matches {
                return exits;
            }
            decided = false;
            exits |= Exits::THROW.when(self.guarded);
        }
        exits | Exits::NEXT
    }

    /// what leaving the body of a loop by `body` does to the loop, apart from going round again
    fn out_of_loop(body: Exits) -> Exits {
        (body - (Exits::NEXT | Exits::CONTINUE | Exits::BREAK))
            | Exits::NEXT.when(body.contains(Exits::BREAK))
    }

    fn for_(&mut self, node: &ast::StmtFor, certain: bool) -> Exits {
        let mut sequence = Sequence::new(certain);
        sequence.then(self.root(&node.iter, certain));
        if sequence.next().is_some() {
            let failed = self.fails(node.target.range());
            sequence.then(self.throws(true) | Exits::OPEN.when(failed));
        }
        let Some(certain) = sequence.next() else {
            return sequence.exits;
        };
        // a program stopped on the header may be back at it after the last item
        let runs = match (&*node.iter, node.iter.inferred_type(&self.model)) {
            _ if self.is_stopped_on_header(node.start(), &node.body) => Truthiness::Ambiguous,
            (Expr::Call(call), Some(Type::KnownInstance(KnownInstanceType::Range(range))))
                if self.is_sole_definition(&call.func)
                    && call
                        .arguments
                        .args
                        .iter()
                        .all(|bound| self.is_settled(bound)) =>
            {
                range.non_emptiness(self.db)
            }
            _ => Truthiness::Ambiguous,
        };
        if runs == Truthiness::AlwaysFalse {
            sequence.then(self.suite(&node.orelse, certain));
            return sequence.exits;
        }
        let runs = runs == Truthiness::AlwaysTrue;
        let body = self.suite(&node.body, certain && runs);
        let mut exits = Self::out_of_loop(body);
        if !runs || body.intersects(Exits::NEXT | Exits::CONTINUE) {
            let runs_out = (Exits::NEXT | Exits::CONTINUE).contains(body);
            exits |= self.suite(&node.orelse, certain && runs_out);
        }
        sequence.then(exits);
        sequence.exits
    }

    fn while_(&mut self, node: &ast::StmtWhile, certain: bool) -> Exits {
        let mut sequence = Sequence::new(certain);
        sequence.then(self.root(&node.test, certain));
        let Some(certain) = sequence.next() else {
            return sequence.exits;
        };
        sequence.then(match self.truth(&node.test) {
            Truthiness::AlwaysTrue => {
                let body = self.suite(&node.body, certain);
                Self::out_of_loop(body)
                    | Exits::HANG.when(body.intersects(Exits::NEXT | Exits::CONTINUE))
            }
            Truthiness::AlwaysFalse => self.suite(&node.orelse, certain),
            Truthiness::Ambiguous => {
                Self::out_of_loop(self.suite(&node.body, false))
                    | Exits::HANG
                    | self.suite(&node.orelse, false)
                    | self.throws(true)
            }
            Truthiness::Uninhabited => Exits::OPEN,
        });
        sequence.exits
    }

    fn with(&mut self, node: &ast::StmtWith, certain: bool) -> Exits {
        let mut sequence = Sequence::new(certain);
        let mut swallows = false;
        let mut never_exits = false;
        let outer = self.guarded;
        for item in &node.items {
            let Some(certain) = sequence.next() else {
                break;
            };
            sequence.then(self.root(&item.context_expr, certain));
            if sequence.next().is_some() {
                let enter = if node.is_async {
                    "__aenter__"
                } else {
                    "__enter__"
                };
                let never_enters = item
                    .context_expr
                    .inferred_type(&self.model)
                    .is_none_or(|ty| self.never_gets_past(ty, enter));
                sequence.then(self.throws(true) | Exits::OPEN.when(never_enters));
            }
            swallows |= self.may_swallow(&item.context_expr, node.is_async);
            never_exits |= self.never_exits(&item.context_expr, node.is_async);
            self.guarded |= swallows;
            if let Some(target) = item.optional_vars.as_deref() {
                self.store(target, &mut sequence);
            }
        }
        // python comes back to the header to leave the block, so a program stopped on it may have
        // run the body already
        let is_leaving = self.is_stopped_on_header(node.start(), &node.body);
        if let Some(certain) = sequence.next() {
            sequence.then(self.suite(&node.body, certain && !is_leaving));
        }
        self.guarded = outer;
        self.out_of_with(sequence.exits, swallows, never_exits) | Exits::NEXT.when(is_leaving)
    }

    /// the ways out of a `with` statement whose managers and body are left by `exits`
    ///
    /// leaving it runs the managers once more, which may raise something of their own
    fn out_of_with(&mut self, mut exits: Exits, swallows: bool, never_exits: bool) -> Exits {
        if swallows && exits.intersects(Exits::CATCHABLE) {
            exits |= Exits::NEXT;
        }
        exits.remove(Exits::THROW);
        exits | (self.throws(true) & Exits::THROW) | Exits::OPEN.when(never_exits)
    }

    fn never_exits(&self, manager: &Expr, is_async: bool) -> bool {
        let exit = if is_async { "__aexit__" } else { "__exit__" };
        manager
            .inferred_type(&self.model)
            .is_none_or(|ty| self.never_gets_past(ty, exit))
    }

    fn may_swallow(&self, manager: &Expr, is_async: bool) -> bool {
        let exit = if is_async { "__aexit__" } else { "__exit__" };
        // one a subclass may have written says the same only where the base declares it
        let is_declared = |ty: Type<'db>| {
            matches!(
                self.written_on_the_class(ty, exit),
                Some(Type::FunctionLiteral(function)) if declares_its_return(self.db, function)
            )
        };
        !self.lasting_type(manager).is_some_and(|ty| {
            let is_known = match ty {
                Type::Union(managers) => {
                    managers.elements(self.db).iter().copied().all(is_declared)
                }
                manager => is_declared(manager),
            };
            let mode = EvaluationMode::from_is_async(is_async);
            is_known
                // one whose exit method returns `Any` is only taken not to swallow
                && ty.exception_suppression(self.db, &self.env, mode)
                    != ExceptionSuppression::Unknown
                && manager_may_swallow(self.db, &self.env, ty, mode).is_never()
        })
    }

    /// what is left of `node` once its body is left by `body`
    fn after_try_body(&mut self, node: &ast::StmtTry, body: Exits, certain: bool) -> Exits {
        let raised = self.raised.take();
        let mut exits = body - Exits::NEXT;
        if !node.handlers.is_empty() && body.intersects(Exits::CATCHABLE) {
            let raised = raised.filter(|_| {
                certain && !node.is_star && (body == Exits::RAISE || body == Exits::UNKNOWN_RAISE)
            });
            exits = match raised {
                Some(raised) => self.handle_known(node, raised, body),
                None => {
                    let mut handled = exits;
                    if !self.guarded {
                        handled.remove(Exits::THROW);
                    }
                    for handler in &node.handlers {
                        let ast::ExceptHandler::ExceptHandler(handler) = handler;
                        handled |= self.suite(&handler.body, false);
                    }
                    handled
                }
            };
        }
        if body.contains(Exits::NEXT) {
            exits |= self.suite(&node.orelse, certain && body == Exits::NEXT);
        }
        self.finally(node, exits, certain)
    }

    /// what the handlers of `node` do with exactly `raised`, which the body certainly raised
    fn handle_known(&mut self, node: &ast::StmtTry, raised: Type<'db>, body: Exits) -> Exits {
        let mut exits = Exits::empty();
        let mut decided = true;
        for handler in &node.handlers {
            let ast::ExceptHandler::ExceptHandler(handler) = handler;
            let class = handler
                .type_
                .as_deref()
                .map(|class| class.inferred_type(&self.model).unwrap_or(Type::unknown()));
            let is_settled = handler
                .type_
                .as_deref()
                .is_none_or(|class| self.is_settled(class) && !self.fails(class.range()));
            let catches = if is_settled {
                handler_catches(self.db, &self.env, class).catches(self.db, &self.env, raised)
            } else {
                Truthiness::Ambiguous
            };
            match catches {
                Truthiness::AlwaysFalse => {}
                Truthiness::AlwaysTrue => {
                    return exits | self.suite(&handler.body, decided);
                }
                Truthiness::Ambiguous | Truthiness::Uninhabited => {
                    decided = false;
                    exits |= self.suite(&handler.body, false);
                }
            }
        }
        exits | body
    }

    fn finally(&mut self, node: &ast::StmtTry, exits: Exits, certain: bool) -> Exits {
        if node.finalbody.is_empty() {
            return exits;
        }
        let raised = self.raised.take();
        let last = self.suite(
            &node.finalbody,
            certain && !exits.intersects(Exits::SKIPS_FINALLY),
        );
        if !last.contains(Exits::NEXT) {
            // python drops what it was doing for the way the clause itself leaves by, and that is
            // only where it got to the clause
            return last | (exits & Exits::SKIPS_FINALLY);
        }
        self.raised = raised;
        (last - Exits::NEXT) | exits
    }

    fn is_stopped_on_header(&self, start: TextSize, body: &[Stmt]) -> bool {
        self.stop.is_some_and(|stop| {
            start <= stop && body.first().is_none_or(|first| stop < first.start())
        })
    }

    // ---- expressions

    /// `exprs` evaluated one after the other, each on behalf of a statement
    fn roots<'e>(&mut self, exprs: impl IntoIterator<Item = &'e Expr>, certain: bool) -> Sequence {
        let mut sequence = Sequence::new(certain);
        for expr in exprs {
            let Some(certain) = sequence.next() else {
                break;
            };
            sequence.then(self.root(expr, certain));
        }
        sequence
    }

    /// `expr`, evaluated on behalf of a statement
    ///
    /// where an operation in it is about to fail nothing is said about any of it, because which
    /// of its parts come first is no longer the whole question
    fn root(&mut self, expr: &Expr, certain: bool) -> Exits {
        if self.fails(expr.range()) {
            self.expr(expr, false) | Exits::OPEN
        } else {
            self.expr(expr, certain)
        }
    }

    /// whether something in `stmt` fails before its `body`
    fn header_fails(&self, stmt: &Stmt, body: &[Stmt]) -> bool {
        let end = body.first().map_or(stmt.end(), Ranged::start);
        let header = TextRange::new(stmt.start(), end);
        self.failing
            .iter()
            .any(|failure| header.contains_range(*failure))
    }

    fn fails(&self, range: TextRange) -> bool {
        self.failing
            .iter()
            .any(|failure| range.contains_range(*failure) || failure.contains_range(range))
    }

    fn expr(&mut self, expr: &Expr, certain: bool) -> Exits {
        match expr {
            Expr::BoolOp(node) => {
                let short_circuit = Truthiness::from(node.op.is_or());
                let mut sequence = Sequence::new(certain);
                let mut may_stop = false;
                for (index, value) in node.values.iter().enumerate() {
                    let Some(certain) = sequence.next() else {
                        break;
                    };
                    let exits = self.expr(value, certain && !may_stop);
                    sequence.then(exits | Exits::NEXT.when(may_stop));
                    // the last operand is the value, and is not tested here
                    if index + 1 == node.values.len() {
                        break;
                    }
                    let truth = self.truth(value);
                    if truth == Truthiness::Uninhabited {
                        sequence.then(Exits::OPEN);
                        break;
                    }
                    if truth == short_circuit {
                        break;
                    }
                    if truth.is_ambiguous() && sequence.next().is_some() {
                        may_stop = true;
                        let throws = self.truth_test_throws(value, false);
                        sequence.then(throws);
                    }
                }
                sequence.exits
            }
            Expr::If(node) => {
                let mut sequence = Sequence::new(certain);
                sequence.then(self.expr(&node.test, certain));
                let Some(certain) = sequence.next() else {
                    return sequence.exits;
                };
                sequence.then(match self.truth(&node.test) {
                    Truthiness::AlwaysTrue => self.expr(&node.body, certain),
                    Truthiness::AlwaysFalse => self.expr(&node.orelse, certain),
                    Truthiness::Ambiguous => {
                        self.expr(&node.body, false)
                            | self.expr(&node.orelse, false)
                            | self.truth_test_throws(&node.test, false)
                    }
                    Truthiness::Uninhabited => Exits::OPEN,
                });
                sequence.exits
            }
            Expr::BinOp(node) if node.op == ast::Operator::Coalesce => {
                let mut sequence = Sequence::new(certain);
                sequence.then(self.expr(&node.left, certain));
                let Some(certain) = sequence.next() else {
                    return sequence.exits;
                };
                sequence.then(match self.is_absent(&node.left) {
                    Truthiness::AlwaysTrue => self.expr(&node.right, certain),
                    Truthiness::AlwaysFalse => Exits::NEXT,
                    Truthiness::Ambiguous => Exits::NEXT | self.expr(&node.right, false),
                    Truthiness::Uninhabited => Exits::OPEN,
                });
                sequence.exits
            }
            Expr::Statement(node) => self.stmt(&node.stmt, certain),
            Expr::Named(node) => {
                let exits = self.expr(&node.value, certain);
                self.assign(&node.target, Some(&node.value));
                exits
            }
            Expr::Await(node) => {
                let mut sequence = Sequence::new(certain);
                sequence.then(self.expr(&node.value, certain));
                let Some(certain) = sequence.next() else {
                    return sequence.exits;
                };
                sequence.then(match node.value.as_ref() {
                    Expr::Call(call) if call.cast_kind.is_none() => {
                        self.call_end(&call.func, expr, true, certain)
                    }
                    _ => self.throws(true) | self.contradiction(expr),
                });
                sequence.exits
            }
            _ => {
                let mut sequence = Sequence::new(certain);
                let mut evaluated = BTreeSet::new();
                for_each_certain_child(expr, &mut |child| {
                    evaluated.insert((child.start(), child.end()));
                    if let Some(certain) = sequence.next() {
                        sequence.then(self.expr(child, certain));
                    }
                });
                if has_uncertain_children(expr) && sequence.next().is_some() {
                    let mut children = Children { found: Vec::new() };
                    source_order::walk_expr(&mut children, expr);
                    for child in children.found {
                        if !evaluated.contains(&(child.start(), child.end())) {
                            sequence.exits |= self.expr(child, false);
                        }
                    }
                }
                if let Some(certain) = sequence.next() {
                    sequence.then(self.operation(expr, certain));
                }
                sequence.exits
            }
        }
    }

    /// the ways out of what `expr` itself does, once its operands are evaluated
    fn operation(&mut self, expr: &Expr, certain: bool) -> Exits {
        match expr {
            Expr::Call(call) if call.cast_kind.is_none() => {
                if is_optional_chain_link(&call.func) {
                    self.call_end(&call.func, expr, false, false) | Exits::NEXT
                } else {
                    self.call_end(&call.func, expr, false, certain)
                }
            }
            Expr::Yield(_) | Expr::YieldFrom(_) => {
                self.disturbed = true;
                Exits::NEXT | Exits::UNKNOWN_RAISE | Exits::HANG
            }
            Expr::UnaryOp(node) if node.op == ast::UnaryOp::Propagate => {
                Exits::NEXT | Exits::RETURN | self.contradiction(expr)
            }
            // `value!` raises where there is no value, which is an `assert` as much as it is an
            // operation
            Expr::UnaryOp(node)
                if matches!(node.op, ast::UnaryOp::Force | ast::UnaryOp::ChainedForce) =>
            {
                let has_no_absent_case = self.is_settled(&node.operand)
                    && expr.inferred_type(&self.model) == node.operand.inferred_type(&self.model);
                Exits::NEXT
                    | Exits::UNKNOWN_RAISE.when(!has_no_absent_case)
                    | self.contradiction(expr)
            }
            Expr::Name(node) if node.ctx.is_load() => {
                let is_bound = self.is_certainly_bound(node);
                let runs_nothing = !self.may_import(node)
                    // a name nothing binds may be a member of a receiver
                    && (is_bound || self.is_bound_in_this_file(node))
                    && expr
                        .inferred_type(&self.model)
                        .is_some_and(|ty| !ty.is_dynamic());
                self.throws(!runs_nothing)
                    | self.may_be_missing(!is_bound)
                    | self.contradiction(expr)
            }
            // a subclass may make a property of anything, a method too, and what is in a module
            // may come from an import that waits to be asked
            Expr::Attribute(_) => {
                self.throws(!self.is_settled_attribute(expr)) | self.contradiction(expr)
            }
            Expr::Subscript(_) => self.throws(true) | self.contradiction(expr),
            Expr::Compare(node) => {
                let source_type = self.file.file(self.db).source_type(self.db);
                let runs_nothing = (is_identity_test(node) && !node.has_type_test(source_type))
                    || self.is_settled(expr)
                    || node
                        .operands
                        .iter()
                        .all(|operand| self.is_plain(operand) && self.is_settled(operand));
                self.throws(!runs_nothing) | self.contradiction(expr)
            }
            Expr::UnaryOp(ast::ExprUnaryOp {
                op: ast::UnaryOp::Not,
                operand,
                ..
            }) => self.truth_test_throws(operand, false),
            Expr::BinOp(node) => {
                // `1 / 0` is all plain values, and has none
                let runs_nothing = self.is_one_value(expr)
                    && [&node.left, &node.right].into_iter().all(|operand| {
                        self.is_plain_number_or_text(operand) && self.is_settled(operand)
                    });
                self.throws(!runs_nothing) | self.contradiction(expr)
            }
            Expr::UnaryOp(node) => {
                let runs_nothing =
                    self.is_plain_number_or_text(&node.operand) && self.is_settled(&node.operand);
                self.throws(!runs_nothing) | self.contradiction(expr)
            }
            Expr::Named(_)
            | Expr::Lambda(_)
            | Expr::List(_)
            | Expr::Tuple(_)
            | Expr::Name(_)
            | Expr::StringLiteral(_)
            | Expr::BytesLiteral(_)
            | Expr::NumberLiteral(_)
            | Expr::BooleanLiteral(_)
            | Expr::NoneLiteral(_)
            | Expr::EllipsisLiteral(_) => Exits::NEXT,
            _ => self.throws(true),
        }
    }

    /// the ways out of `whole`, a call to `callee` or the `await` of one
    fn call_end(&mut self, callee: &Expr, whole: &Expr, is_await: bool, certain: bool) -> Exits {
        if let Some(call) = whole.as_call_expr()
            && (!self.model.call_conversions(call).is_empty()
                || self.has_a_default_that_never_returns(call))
        {
            return self.conversions(true);
        }
        let Some(callee_ty) = callee.inferred_type(&self.model) else {
            return Exits::OPEN;
        };
        // a name has no value only where the checker thinks nothing runs
        if callee_ty.is_never() {
            return Exits::OPEN;
        }
        let ends_seeded = self.never_returns(&self.model, callee_ty, whole, is_await);
        let unseeded_ty = callee
            .inferred_type(&self.unseeded)
            .filter(|ty| !ty.is_never());
        let ends_unseeded =
            unseeded_ty.is_some_and(|ty| self.never_returns(&self.unseeded, ty, whole, is_await));

        let mut may_hang = false;
        if ends_seeded || ends_unseeded {
            if !self.is_certain_callee(callee, callee_ty) {
                return Exits::OPEN;
            }
            // what the observations say of the body holds of the one call the program is in
            let body = unseeded_ty
                .and_then(|ty| visible_body(self.db, ty))
                .or_else(|| visible_body(self.db, callee_ty));
            if let Some((overload, is_declared)) = body {
                let end = call_end_of_body(self.db, overload, is_declared, self.stopped);
                if (end.may_return || end.is_open) && !is_declared {
                    return Exits::OPEN;
                }
                may_hang = end.may_hang;
            }
        }

        let raised = match (ends_seeded, ends_unseeded) {
            (false, false) => {
                let never_makes_one = callee_ty.is_class_literal()
                    && ["__new__", "__init__"]
                        .into_iter()
                        .any(|constructor| self.never_gets_past(callee_ty, constructor));
                let is_class_test = matches!(callee_ty, Type::FunctionLiteral(function) if matches!(
                    function.known(self.db),
                    Some(KnownFunction::IsInstance | KnownFunction::IsSubclass)
                )) && self.is_one_value(whole)
                    && self.is_sole_definition(callee)
                    && whole.as_call_expr().is_some_and(|call| {
                        call.arguments
                            .args
                            .get(1)
                            .is_some_and(|class| self.decides_its_instances(class))
                    });
                let makes_an_exception = callee_ty.is_class_literal()
                    && whole.as_call_expr().is_some_and(|call| {
                        constructs_certainly(self.db, &self.env, callee_ty, Some(&call.arguments))
                    })
                    && self.exact_exception(whole).is_some();
                return self.throws(!is_class_test && !makes_an_exception)
                    | Exits::OPEN.when(never_makes_one);
            }
            (true, true) => unseeded_ty.filter(|_| !is_await).and_then(|callee| {
                let solution = whole
                    .as_call_expr()
                    .and_then(|call| self.unseeded.call_solution(call))
                    // what a stale argument solves a type parameter to is no more than a guess
                    .filter(|solution| {
                        matches!(solution, CallSolution::Unbound) || self.arguments_hold(whole)
                    });
                call_exceptions(
                    self.db,
                    &self.unseeded.program_environment(),
                    callee,
                    solution,
                    |overload, is_declared| {
                        call_end_of_body(self.db, overload, is_declared, self.stopped)
                            .raises_a_known_exception
                    },
                )
            }),
            // the observations are of one frame. what they decide in the body of a function is
            // true of the call the program is in, and says nothing about another call to it, so
            // only what the callee declares is believed
            (true, false)
                if visible_body(self.db, callee_ty).is_none_or(|(_, is_declared)| is_declared) =>
            {
                None
            }
            (true, false) | (false, true) => return Exits::OPEN,
        };

        self.disturbed = true;
        let may_hang = Exits::HANG.when(may_hang);
        self.raised = None;
        match raised {
            Some(raised) => {
                let raised = raised.display(self.db, &self.env).to_string();
                self.report(certain, whole.range(), EndingKind::Raises(raised));
                Exits::RAISE | may_hang
            }
            None => {
                self.report(certain, whole.range(), EndingKind::NeverReturns);
                Exits::NEVER | may_hang
            }
        }
    }

    /// whether a parameter of what `call` calls has a default that never returns, in basedpython,
    /// where each call works its defaults out
    fn has_a_default_that_never_returns(&self, call: &ast::ExprCall) -> bool {
        let Some((overload, _)) = call
            .func
            .inferred_type(&self.model)
            .and_then(|callee| visible_body(self.db, callee))
        else {
            return false;
        };
        let file = overload.program_file(self.db);
        if !file.file(self.db).source_type(self.db).is_basedpython() {
            return false;
        }
        let parsed = parsed_module(self.db, file.python_file(self.db)).load(self.db);
        let model = SemanticModel::new(self.db, file);
        overload
            .node(self.db, overload.file(self.db), &parsed)
            .parameters
            .iter_non_variadic_params()
            .filter_map(|parameter| parameter.default())
            .any(|default| contains_never(&model, default))
    }

    /// whether a call to a value of type `callee` never returns
    ///
    /// a generic callee has to say so whatever it is called with: a type parameter solved to
    /// `Never` says that the result cannot be described, not that there is none. that is so of a
    /// parameter of the class a method is of too, as in `Box([]).get()`, though its type has the
    /// solution written in already
    fn never_returns(
        &self,
        model: &SemanticModel<'db>,
        callee: Type<'db>,
        whole: &Expr,
        is_await: bool,
    ) -> bool {
        let env = model.program_environment();
        let returns_a_parameter = |function: FunctionType<'db>| {
            function
                .literal(self.db)
                .signature(self.db)
                .overloads
                .iter()
                .any(|signature| signature.return_ty.has_typevar(self.db, &env))
        };
        if called_function(self.db, callee).is_some_and(returns_a_parameter) {
            return false;
        }
        is_non_terminal_call(self.db, &env, callee, is_await, || {
            // which overload the call is of, and so whether it returns, is up to the arguments
            let is_undecided =
                callee
                    .try_upcast_to_callable(self.db, &env)
                    .is_none_or(|callables| {
                        callables
                            .signatures(self.db)
                            .any(|signature| signature.return_ty.has_typevar(self.db, &env))
                            || (callables.signatures(self.db).count() > 1
                                && !self.arguments_hold(whole))
                    });
            if is_undecided {
                Type::unknown()
            } else {
                whole.inferred_type(model).unwrap_or(Type::unknown())
            }
        })
        .is_always_false()
    }

    /// a value of no type is one the checker thinks cannot be there, so whatever the walk
    /// concluded to get here is wrong somewhere
    fn contradiction(&self, expr: &Expr) -> Exits {
        Exits::OPEN.when(
            expr.inferred_type(&self.model)
                .is_some_and(|ty| ty.is_never()),
        )
    }

    /// whether the checker has worked out the one value `expr` has, and so that it has one
    fn is_one_value(&self, expr: &Expr) -> bool {
        expr.inferred_type(&self.model)
            .is_some_and(|ty| ty.display_value(self.db, &self.env).is_some())
    }

    /// which way `test` goes when the program gets to it
    fn truth(&self, test: &Expr) -> Truthiness {
        self.settled_answer(test, |ty| ty.bool(self.db, &self.env))
    }

    /// which way `test`, which is settled, goes
    fn settled_truth(&self, test: &Expr) -> Truthiness {
        match test.inferred_type(&self.model) {
            Some(ty) if ty.is_never() => Truthiness::Uninhabited,
            Some(ty) => ty.bool(self.db, &self.env),
            None => Truthiness::Ambiguous,
        }
    }

    /// what `answer` says of the value of `expr`, where the program is known to have that value
    fn settled_answer(
        &self,
        expr: &Expr,
        answer: impl FnOnce(Type<'db>) -> Truthiness,
    ) -> Truthiness {
        match expr.inferred_type(&self.model) {
            Some(ty) if ty.is_never() => Truthiness::Uninhabited,
            Some(ty) if self.is_settled(expr) => answer(ty),
            _ => Truthiness::Ambiguous,
        }
    }

    /// whether `value` is what `??` goes on to its other side for
    fn is_absent(&self, value: &Expr) -> Truthiness {
        let none = Type::none(self.db, &self.env);
        self.settled_answer(value, |ty| {
            if ty.is_subtype_of(self.db, &self.env, none) {
                Truthiness::AlwaysTrue
            } else if ty.is_disjoint_from(self.db, &self.env, none) {
                Truthiness::AlwaysFalse
            } else {
                Truthiness::Ambiguous
            }
        })
    }

    /// what testing the truth of `test`, which is not decided, adds to the ways out
    fn truth_test_throws(&mut self, test: &Expr, is_pattern: bool) -> Exits {
        let makes_a_bool = match test {
            Expr::UnaryOp(node) => node.op == ast::UnaryOp::Not,
            Expr::Compare(node) => node.ops.iter().all(|op| {
                use ast::CmpOp::{In, Is, IsNot, NotIn};
                matches!(op, Is | IsNot | In | NotIn)
            }),
            _ => false,
        };
        let is_bool = !is_pattern
            && (makes_a_bool
                || self.lasting_type(test).is_some_and(|ty| {
                    !ty.is_dynamic()
                        && ty.is_subtype_of(
                            self.db,
                            &self.env,
                            KnownClass::Bool.to_instance(self.db, &self.env),
                        )
                }));
        self.throws(!is_bool && self.truth(test).is_ambiguous())
    }

    /// whether the pattern of the `if let` or `let` that matches `subject` does
    fn pattern_matches(&self, subject: &Expr, pattern: &ast::Pattern) -> Truthiness {
        let index = semantic_index(self.db, self.file);
        let (Some(expression), Some(scope)) = (
            index.try_expression(subject),
            index.try_expression_scope_id(&ast::ExprRef::from(subject)),
        ) else {
            return Truthiness::Ambiguous;
        };
        index
            .use_def_map(self.db, scope)
            .predicates()
            .iter()
            .find_map(|predicate| match predicate.node {
                PredicateNode::Pattern(predicate)
                    if predicate.subject(self.db) == PatternSubject::Expression(expression) =>
                {
                    Some(self.pattern_truth(predicate, subject, pattern))
                }
                _ => None,
            })
            .unwrap_or(Truthiness::Ambiguous)
    }

    fn pattern_truth(
        &self,
        predicate: PatternPredicate<'db>,
        subject: &Expr,
        pattern: &ast::Pattern,
    ) -> Truthiness {
        if pattern.is_irrefutable() {
            Truthiness::AlwaysTrue
        } else if self.is_settled(subject) && self.is_settled_pattern(pattern) {
            analyze_pattern_predicate(self.db, predicate)
        } else {
            Truthiness::Ambiguous
        }
    }
}

/// whether what `function` returns is written on it
///
/// that a decorator, or the method it overrides, supplies a return type for it does not count: only
/// what is written there is a promise about whatever ends up in its place. a stub of
/// basedpython leaves `-> None` out, and promises it all the same
fn declares_its_return<'db>(db: &'db dyn Db, function: FunctionType<'db>) -> bool {
    let overload = function.literal(db).last_definition;
    let file = overload.file(db);
    if file.is_stub(db) && file.source_type(db).is_basedpython() {
        return true;
    }
    let parsed = parsed_module(db, overload.python_file(db)).load(db);
    overload
        .node(db, overload.file(db), &parsed)
        .returns
        .is_some()
}

/// the function a value of type `callee` is, or is bound from
fn called_function<'db>(db: &'db dyn Db, callee: Type<'db>) -> Option<FunctionType<'db>> {
    match callee {
        Type::FunctionLiteral(function) => Some(function),
        Type::BoundMethod(method) => method.function(db),
        _ => None,
    }
}

/// the function definition a call to `callee` runs, and whether what it returns is written there
fn visible_body<'db>(db: &'db dyn Db, callee: Type<'db>) -> Option<(OverloadLiteral<'db>, bool)> {
    let function = called_function(db, callee)?;
    let (_, implementation) = function.overloads_and_implementation(db);
    let implementation = implementation?;
    let is_declared = declares_its_return(db, function);
    (!implementation.file(db).is_stub(db)).then_some((implementation, is_declared))
}

/// whether `expr` has parts that python may or may not evaluate, apart from those
/// [`Walker::expr`] decides and those that only spell a type or belong to a function
fn has_uncertain_children(expr: &Expr) -> bool {
    match expr {
        Expr::Call(node) => node.cast_kind.is_none() && is_optional_chain_link(&node.func),
        Expr::Subscript(node) => {
            !node.is_typeof && !node.is_type_decoration && is_optional_chain_link(&node.value)
        }
        // each part is certain, belongs to a function, or is seen to by `Walker::expr`
        Expr::BoolOp(_)
        | Expr::Named(_)
        | Expr::BinOp(_)
        | Expr::UnaryOp(_)
        | Expr::Lambda(_)
        | Expr::If(_)
        | Expr::Dict(_)
        | Expr::Set(_)
        | Expr::Await(_)
        | Expr::Yield(_)
        | Expr::YieldFrom(_)
        | Expr::FString(_)
        | Expr::TString(_)
        | Expr::StringLiteral(_)
        | Expr::BytesLiteral(_)
        | Expr::NumberLiteral(_)
        | Expr::BooleanLiteral(_)
        | Expr::NoneLiteral(_)
        | Expr::EllipsisLiteral(_)
        | Expr::Attribute(_)
        | Expr::Starred(_)
        | Expr::Name(_)
        | Expr::List(_)
        | Expr::Tuple(_)
        | Expr::Slice(_) => false,
        _ => true,
    }
}

/// the expressions directly inside another
struct Children<'a> {
    found: Vec<&'a Expr>,
}

impl<'a> SourceOrderVisitor<'a> for Children<'a> {
    fn visit_expr(&mut self, expr: &'a Expr) {
        self.found.push(expr);
    }
}

/// whether `expr`, or an expression inside it, has no value
fn contains_never(model: &SemanticModel<'_>, expr: &Expr) -> bool {
    struct Finder<'a, 'db> {
        model: &'a SemanticModel<'db>,
        found: bool,
    }
    impl<'a> SourceOrderVisitor<'a> for Finder<'_, '_> {
        fn visit_expr(&mut self, expr: &'a Expr) {
            self.found |= expr
                .inferred_type(self.model)
                .is_some_and(|ty| ty.is_never());
            if !self.found {
                source_order::walk_expr(self, expr);
            }
        }
    }
    let mut finder = Finder {
        model,
        found: false,
    };
    finder.visit_expr(expr);
    finder.found
}

fn contains_statement_expression(stmt: &Stmt) -> bool {
    struct Finder(bool);
    impl<'a> SourceOrderVisitor<'a> for Finder {
        fn visit_expr(&mut self, expr: &'a Expr) {
            self.0 |= expr.is_statement_expr();
            if !self.0 {
                source_order::walk_expr(self, expr);
            }
        }
    }
    let mut finder = Finder(false);
    source_order::walk_stmt(&mut finder, stmt);
    finder.0
}
