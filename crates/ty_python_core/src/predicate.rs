//! _Predicates_ are Python expressions whose runtime values can affect type inference.
//!
//! We currently use predicates in two places:
//!
//! - [_Narrowing constraints_][crate::narrowing_constraints] constrain the type of
//!   a binding that is visible at a particular use.
//! - [_Reachability constraints_][crate::reachability_constraints] determine the
//!   static reachability of a binding, and the reachability of a statement or expression.

use std::cmp::Reverse;

use crate::Program;
use ruff_db::PythonFile;
use ruff_db::files::File;
use ruff_index::{FrozenIndexVec, Idx, IndexVec};
use ruff_python_ast::{self as ast, NodeIndex, Singleton, name::Name};
use ruff_text_size::TextRange;
use rustc_hash::FxHashMap;

use crate::ProgramFile;
use crate::ast_ids::ExpressionNodeKey;
use crate::db::Db;
use crate::definition::Definition;
use crate::expression::Expression;
use crate::reachability_constraints::ScopedReachabilityConstraintId;
use crate::scope::{FileScopeId, ScopeId};
use crate::symbol::ScopedSymbolId;

/// basedpython: the atoms a reader supplies the truth of, rather than a query deciding it
/// ([`PredicateNode::ReadAsType`]), and where a decision diagram orders each of them
///
/// a reading atom is ordered right above the predicates its operation adds up to and including
/// the short-circuit of its last operand before the final one, and below every predicate added
/// after. so the gates of one operation share their reading atom at the top, as in
/// `(a := x) and (b := x)`, and an operation in the final operand, as in `p or (q and (y := 0))`,
/// is ordered above it with its own reading atom next to its own short-circuits. ordering every
/// reading atom above every other atom splits a diagram into a copy for each combination of
/// readings
#[derive(Debug, Default)]
pub(crate) struct ReaderAtoms {
    /// each reading atom, with the first predicate added after it is closed, `None` while open
    closes: FxHashMap<ScopedPredicateId, Option<ScopedPredicateId>>,
}

impl ReaderAtoms {
    pub(crate) fn is_empty(&self) -> bool {
        self.closes.is_empty()
    }

    pub(crate) fn contains(&self, atom: ScopedPredicateId) -> bool {
        self.closes.contains_key(&atom)
    }

    pub(crate) fn open(&mut self, atom: ScopedPredicateId) {
        self.closes.insert(atom, None);
    }

    /// records that every predicate added from here on is ordered above `atom`
    pub(crate) fn close(&mut self, atom: ScopedPredicateId, next: ScopedPredicateId) {
        if let Some(close) = self.closes.get_mut(&atom) {
            *close = Some(next);
        }
    }

    /// where `atom` is ordered, the higher rank nearer the root
    ///
    /// the order of two atoms never changes as atoms are added: while a reading atom is open
    /// every predicate added after it is ordered below it, and once it is closed every
    /// predicate added is ordered above it. two reading atoms closed at the same predicate are
    /// ordered as they were opened, the enclosing operation's above
    ///
    /// the rank is the predicate an atom is ordered at (`usize::MAX` for an open reading atom),
    /// then whether it is an ordinary atom, ordered above a reading atom closed at its id, then
    /// the reversed id
    pub(crate) fn rank(&self, atom: ScopedPredicateId) -> (usize, bool, Reverse<usize>) {
        match self.closes.get(&atom) {
            Some(close) => (
                close.map_or(usize::MAX, Idx::index),
                false,
                Reverse(atom.index()),
            ),
            None => (atom.index(), true, Reverse(atom.index())),
        }
    }
}

// A scoped identifier for each `Predicate` in a scope.
#[derive(Clone, Debug, Copy, PartialOrd, Ord, PartialEq, Eq, Hash, get_size2::GetSize)]
pub struct ScopedPredicateId(u32);

impl ScopedPredicateId {
    /// A special ID that is used for an "always true" predicate.
    pub(crate) const ALWAYS_TRUE: ScopedPredicateId = ScopedPredicateId(0xffff_ffff);

    /// A special ID that is used for an "always false" predicate.
    pub(crate) const ALWAYS_FALSE: ScopedPredicateId = ScopedPredicateId(0xffff_fffe);

    const SMALLEST_TERMINAL: ScopedPredicateId = Self::ALWAYS_FALSE;

    fn is_terminal(self) -> bool {
        self >= Self::SMALLEST_TERMINAL
    }
}

impl Idx for ScopedPredicateId {
    #[inline]
    fn new(value: usize) -> Self {
        assert!(value <= (Self::SMALLEST_TERMINAL.0 as usize));
        #[expect(clippy::cast_possible_truncation)]
        Self(value as u32)
    }

    #[inline]
    fn index(self) -> usize {
        debug_assert!(!self.is_terminal());
        self.0 as usize
    }
}

// A collection of predicates for a given scope.
pub type Predicates<'db> = FrozenIndexVec<ScopedPredicateId, Predicate<'db>>;

#[derive(Debug, Default)]
pub(crate) struct PredicatesBuilder<'db> {
    predicates: IndexVec<ScopedPredicateId, Predicate<'db>>,
}

impl<'db> PredicatesBuilder<'db> {
    /// Adds a predicate. Note that we do not deduplicate predicates. If you add a `Predicate`
    /// more than once, you will get distinct `ScopedPredicateId`s for each one. (This lets you
    /// model predicates that might evaluate to different values at different points of execution.)
    pub(crate) fn add_predicate(&mut self, predicate: Predicate<'db>) -> ScopedPredicateId {
        self.predicates.push(predicate)
    }

    /// the id the next predicate added gets
    pub(crate) fn next_id(&self) -> ScopedPredicateId {
        self.predicates.next_index()
    }

    pub(crate) fn build(self) -> Predicates<'db> {
        self.predicates.into()
    }
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
pub struct Predicate<'db> {
    pub node: PredicateNode<'db>,
    pub is_positive: bool,
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, get_size2::GetSize)]
pub(crate) enum PredicateOrLiteral<'db> {
    Literal(bool),
    Predicate(Predicate<'db>),
}

impl PredicateOrLiteral<'_> {
    pub(crate) fn negated(self) -> Self {
        match self {
            PredicateOrLiteral::Literal(value) => PredicateOrLiteral::Literal(!value),
            PredicateOrLiteral::Predicate(Predicate { node, is_positive }) => {
                PredicateOrLiteral::Predicate(Predicate {
                    node,
                    is_positive: !is_positive,
                })
            }
        }
    }
}

/// A call-completion query key owned by the semantic index that creates its expressions.
///
/// Creating it while building predicates lets cached queries use its ID directly, without looking
/// up its components in Salsa's intern table again.
///
/// Tracking the key keeps unrelated revisions from collecting it and invalidating that index.
#[salsa::tracked(debug, heap_size=ruff_memory_usage::heap_size)]
pub struct CallableAndCallExpr<'db> {
    #[returns(copy)]
    pub callable: Expression<'db>,
    #[returns(copy)]
    pub call_expr: Expression<'db>,
    /// Whether the call is wrapped in an `await` expression. If `true`, `call_expr` refers to the
    /// `await` expression rather than the call itself. This is used to detect terminal `await`s of
    /// async functions that return `Never`.
    #[returns(copy)]
    pub is_await: bool,
    /// basedpython: whether the call is made inside a larger expression of its statement, such
    /// as `exit()` in `print(exit())`, rather than being the statement's own call
    ///
    /// such a call ends the flow only when its callee says that it never returns — a function
    /// declared to return `Never`, or whose body never completes, or a value declared with a type
    /// whose call returns `Never` — which is read off the callee's definition rather than the
    /// type the callee has where it is called. a generic call whose result is merely
    /// *specialized* to `Never`, `first(xs)` on a `list[Never]`, is not read as one: that `Never`
    /// is as often an artifact of inference as a claim about control flow, and
    /// `reveal_type(first(xs))` would otherwise end the flow
    #[returns(copy)]
    pub is_nested: bool,
}

// The Salsa heap is tracked separately.
impl get_size2::GetSize for CallableAndCallExpr<'_> {}

/// A call whose completion determines whether an expression statement can continue.
#[derive(Debug)]
pub struct StatementCall<'ast> {
    pub call: &'ast ast::ExprCall,
    pub is_await: bool,
}

impl<'ast> StatementCall<'ast> {
    /// Extracts a direct or awaited call for checking whether an expression statement can return.
    ///
    /// Callers pass the value of an expression statement, such as `sys.exit()` or `await stop()`.
    /// The semantic-index builder uses the returned call to record a reachability constraint:
    /// if the call returns `Never`, subsequent statements are unreachable. The
    /// `redundant-condition-strict` rule uses the same extraction when recognizing defensive exits.
    ///
    /// The `is_await` flag matters for async functions returning `Never`: calling one creates a
    /// coroutine, while awaiting it prevents execution from continuing.
    ///
    /// Calls inside larger expressions, such as `1 + sys.exit()`, are not statement calls.
    /// basedpython: the builder records the ones a statement certainly makes as well, once the
    /// expression each is part of has been visited; see
    /// `evaluation_order::terminal_call_candidates_by_expression`
    pub fn from_expression(expression: &'ast ast::Expr) -> Option<Self> {
        match expression {
            ast::Expr::Call(call) => Some(Self {
                call,
                is_await: false,
            }),
            ast::Expr::Await(ast::ExprAwait { value, .. }) => {
                value.as_call_expr().map(|call| Self {
                    call,
                    is_await: true,
                })
            }
            _ => None,
        }
    }
}

/// basedpython: what can raise at a point where an exception may leave a `with` body.
///
/// A context manager that swallows only some exceptions lets the code after its `with` statement
/// run only when what was raised is one of those. Most points can raise anything, but two say
/// exactly what: looking up a name that may be unbound raises `NameError`, and `raise` raises
/// what it names.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
pub enum CheckpointCause<'db> {
    /// an operation that can raise anything
    Anything,
    /// a name lookup, which raises `NameError` or `UnboundLocalError`
    NameLookup,
    /// a `raise` statement, with the expression it raises
    Raise(Expression<'db>),
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
pub enum PredicateNode<'db> {
    /// The truthiness of an expression in its evaluation context.
    Expression(Expression<'db>),
    /// Whether a context manager's exit return type allows an exception to be suppressed.
    ///
    /// Resolved during type inference because the context manager's type is unavailable during
    /// semantic indexing.
    ContextManagerSuppresses {
        expression: Expression<'db>,
        is_async: bool,
        /// basedpython: what was raised on the way to this exit, for a context manager that
        /// swallows some exceptions but not others
        raised: CheckpointCause<'db>,
    },
    /// Whether semantic evaluation rules out every normal entry into a `finally` suite.
    ///
    /// The continuation is captured before constructing this predicate, so its constraint cannot
    /// depend on the predicate itself. Deferring evaluation preserves terminal cleanup paths when
    /// a context manager's suppression behavior is unavailable during semantic indexing.
    FinallyNormalPathImpossible {
        scope: ScopeId<'db>,
        continuation: ScopedReachabilityConstraintId,
    },
    /// These predicates are recorded for statements with call expressions. As part of
    /// reachability constraints, they are used to determine whether control flow can
    /// continue past this statement or not.
    ///
    /// The predicate evaluates to
    /// [`crate::Truthiness::AlwaysTrue`] in the common case where a call
    /// is inferred as returning an inhabited type: in these situations, we will
    /// infer control flow as flowing through the call expression without
    /// terminating. If it can be statically guaranteed that a call always
    /// returns `Never`/`NoReturn`, however, the predicate evaluates to
    /// [`crate::Truthiness::AlwaysFalse`], signaling that control flow
    /// ends as a result of the call: these call expressions are terminal.
    ///
    /// These predicates never evaluate to
    /// [`crate::Truthiness::Ambiguous`], even if the return type of the
    /// call is `Unknown`/`Any`, because that would result in too many false
    /// positives.
    IsNonTerminalCall(CallableAndCallExpr<'db>),
    /// basedpython: a statement-level call that may be a call to an assertion guard
    /// (`def f(x) -> asserts x`).
    ///
    /// The guard names a place the call narrows once it returns, which is the whole of the
    /// code that follows the call statement — so unlike an ordinary call, this predicate is
    /// recorded as a narrowing constraint on the statement's own flow. Whether the callee is
    /// an assertion guard at all is resolved during type checking; a call to anything else
    /// narrows nothing.
    AssertsCall(CallableAndCallExpr<'db>),
    /// Whether an iterable is statically known to yield at least one item.
    ///
    /// Currently, this predicate is only emitted for direct `range(...)` calls. It is resolved
    /// semantically during type checking, so calls to a shadowed `range` remain ambiguous.
    IsNonEmptyIterable(Expression<'db>),
    Pattern(PatternPredicate<'db>),
    /// Whether control flow takes one branch of an OR pattern instead of its remaining
    /// alternatives. The selected branch is unknown, but recording a predicate and its negation
    /// preserves the fact that exactly one branch is taken.
    OrPatternAlternative(ScopeId<'db>),
    SubjectElementPattern(SubjectElementPatternPredicate<'db>),
    StarImportPlaceholder(StarImportPlaceholderPredicate<'db>),
    /// basedpython: whether a bare `case A:` binds `A` at all.
    ///
    /// The name is a capture only when it is *not* an enum member of the
    /// subject's type — see [`CaseNamePredicateKind`] — so the capture's binding
    /// is recorded under this predicate and disappears where the name turned out
    /// to be a value pattern. Evaluates to [`crate::Truthiness::AlwaysTrue`] or
    /// [`crate::Truthiness::AlwaysFalse`], never to
    /// [`crate::Truthiness::Ambiguous`]: a name either resolves or it does not.
    CaseNameCapture(CaseNameCapturePredicate<'db>),
    /// basedpython: whether the checker reads a boolean operation as a type expression, the
    /// union or intersection `1 or 2` spells in `a: 1 or 2`, which evaluates every operand.
    /// read as a value, `1 or 2` never evaluates `2`
    ///
    /// which it is depends on where the operation is written, `list[1 or 2]` reads it as a type
    /// where `list` is a generic class, which only the checker knows. so each operand after the
    /// first is reached where the operands before it let it be, or where this predicate holds.
    /// it evaluates to [`crate::Truthiness::AlwaysFalse`] unless the reachability is read with
    /// what the checker read as a type
    ReadAsType {
        scope: ScopeId<'db>,
        bool_op: NodeIndex,
        /// the operation's range, which tells an inference starting inside one of its operands
        /// that it runs only where the operand is evaluated
        range: TextRange,
    },
}

/// basedpython: one bare `case A:` name — `case A | B:` records one for each.
#[salsa::tracked(debug, heap_size=ruff_memory_usage::heap_size)]
pub struct CaseNameCapturePredicate<'db> {
    #[returns(ref)]
    pub kind: CaseNamePredicateKind<'db>,
}

// The Salsa heap is tracked separately.
impl get_size2::GetSize for CaseNameCapturePredicate<'_> {}

impl<'db> From<CaseNameCapturePredicate<'db>> for PredicateOrLiteral<'db> {
    fn from(predicate: CaseNameCapturePredicate<'db>) -> Self {
        PredicateOrLiteral::Predicate(Predicate {
            node: PredicateNode::CaseNameCapture(predicate),
            is_positive: true,
        })
    }
}

/// A pattern predicate applied to one expression in a sequence-display subject.
///
/// The full pattern determines the predicate's truth value, while `target` selects the subject
/// occurrence whose aligned pattern constraint should be applied to a binding.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
pub struct SubjectElementPatternPredicate<'db> {
    pub pattern: PatternPredicate<'db>,
    pub target: ExpressionNodeKey,
}

/// Structural details for sequence patterns that affect narrowing and reachability.
#[derive(Debug, Clone, Hash, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub struct SequencePatternPredicateKind<'db> {
    pub patterns: Box<[PatternPredicateKind<'db>]>,
}

impl<'db> SequencePatternPredicateKind<'db> {
    /// Return `true` for `case [*rest]`, the only sequence pattern with no
    /// length or element constraints.
    pub fn is_irrefutable(&self) -> bool {
        matches!(self.patterns.as_ref(), [PatternPredicateKind::Star(_)])
    }

    /// Return the patterns before and after the starred element.
    pub fn split_around_star(
        &self,
    ) -> Option<(&[PatternPredicateKind<'db>], &[PatternPredicateKind<'db>])> {
        let star_index = self
            .patterns
            .iter()
            .position(|pattern| matches!(pattern, PatternPredicateKind::Star(_)))?;
        let (prefix, star_and_suffix) = self.patterns.split_at(star_index);
        Some((prefix, &star_and_suffix[1..]))
    }
}

/// Structural details for a class pattern.
#[derive(Debug, Clone, Hash, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub struct ClassPatternPredicateKind<'db> {
    pub class: Expression<'db>,
    /// The positional subpatterns, in source order, with any starred wildcard
    /// left out — it matches nothing itself, it only moves the subpatterns
    /// written after it to the end of `__match_args__`.
    pub positional: Box<[PatternPredicateKind<'db>]>,
    /// basedpython `case A(x, *_, y)`: how many of `positional` were written
    /// after the starred wildcard, and so name the *last* entries of
    /// `__match_args__` rather than the first. `0` for every python class
    /// pattern, and for a `*_` written last — `case A(x, *_)` accepts exactly
    /// what `case A(x)` does
    pub positional_from_end: usize,
    pub keywords: Box<[ClassPatternKeywordPredicateKind<'db>]>,
}

impl ClassPatternPredicateKind<'_> {
    pub fn is_empty(&self) -> bool {
        self.positional.is_empty() && self.keywords.is_empty()
    }
}

#[derive(Debug, Clone, Hash, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub struct ClassPatternKeywordPredicateKind<'db> {
    pub attr: Name,
    pub pattern: PatternPredicateKind<'db>,
}

/// Structural details for a mapping pattern.
#[derive(Debug, Clone, Hash, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub struct MappingPatternPredicateKind<'db> {
    pub entries: Box<[MappingPatternEntryPredicateKind<'db>]>,
    pub rest: Option<Name>,
}

impl MappingPatternPredicateKind<'_> {
    pub fn is_irrefutable(&self) -> bool {
        self.entries.is_empty()
    }
}

#[derive(Debug, Clone, Hash, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub struct MappingPatternEntryPredicateKind<'db> {
    pub key: Expression<'db>,
    pub pattern: PatternPredicateKind<'db>,
}

/// basedpython: a bare `case A:` matched directly against the subject.
///
/// Such a name is a capture in python, but in basedpython it is first offered to
/// ty's context-sensitive resolution: an unambiguous enum member of the subject's
/// type makes it a *value* pattern, and anything else leaves it the capture
/// python spells. Which one it is depends on the subject's type, so this is the
/// one pattern whose shape is not settled until type checking.
///
/// The scope is carried here because the resolution rules are the same as the
/// rest of context-sensitive resolution's: the name must be claimed by no
/// lexical scope, and the enum must be nameable in this one.
#[derive(Debug, Clone, Hash, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub struct CaseNamePredicateKind<'db> {
    pub name: Name,
    pub scope: ScopeId<'db>,

    /// What the case matches, which is what the name is resolved against.
    ///
    /// Held here rather than taken from whatever subject type reaches this node,
    /// because that one has already been narrowed by the preceding cases: by the
    /// last case of an exhaustive `match` nothing of the enum is left, and a name
    /// that stopped resolving there would silently turn back into a capture. What
    /// a name means cannot depend on which case it is written in.
    pub subject: PatternSubject<'db>,
}

/// Pattern structure used for type narrowing, static reachability, and inferring the types of
/// names bound by a successful match.
#[derive(Debug, Clone, Hash, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub enum PatternPredicateKind<'db> {
    Singleton(Singleton),
    Value(Expression<'db>),
    Or(Box<[PatternPredicateKind<'db>]>),
    /// basedpython `P and Q`: matches only what every one of its patterns matches
    And(Box<[PatternPredicateKind<'db>]>),
    Class(ClassPatternPredicateKind<'db>),
    Mapping(MappingPatternPredicateKind<'db>),
    Sequence(SequencePatternPredicateKind<'db>),
    As(Option<Box<PatternPredicateKind<'db>>>, Option<Name>),
    Star(Option<Name>),
    /// basedpython `case A:`
    CaseName(CaseNamePredicateKind<'db>),
}

// Print only the Salsa handle. Following all the links would print the same cases over and over.
#[salsa::tracked(heap_size=ruff_memory_usage::heap_size)]
#[derive(Debug)]
pub struct PatternPredicate<'db> {
    #[returns(copy)]
    pub program_file: ProgramFile<'db>,

    #[returns(copy)]
    pub file_scope: FileScopeId,

    #[returns(copy)]
    pub subject: PatternSubject<'db>,

    #[returns(ref)]
    pub kind: PatternPredicateKind<'db>,

    #[returns(copy)]
    pub guard: Option<Expression<'db>>,

    /// The preceding case in the same match.
    #[returns(copy)]
    pub previous_predicate: Option<PatternPredicate<'db>>,

    /// The checkpoint for binding inference never skips the input to a capture.
    #[returns(copy)]
    pub binding_checkpoint: Option<PatternPredicate<'db>>,

    /// Reachability uses the expanded subject and can cache across captures.
    #[returns(copy)]
    pub reachability_checkpoint: Option<PatternPredicate<'db>>,
}

/// The value a pattern is matched against.
///
/// A `match` case, an `if let` clause and a `let` statement all match an
/// expression the source wrote. basedpython's other destructuring positions —
/// a `for` target, a `with` item, a parameter — have no such expression: the
/// value arrives already bound to a [synthetic binder](ruff_python_ast::destructure_binder_name),
/// and the binder's definition is what says what its type is.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
pub enum PatternSubject<'db> {
    Expression(Expression<'db>),
    Binder(Definition<'db>),
}

// The Salsa heap is tracked separately.
impl get_size2::GetSize for PatternPredicate<'_> {}

impl<'db> PatternPredicate<'db> {
    pub fn file(self, db: &'db dyn Db) -> File {
        self.program_file(db).file(db)
    }

    pub fn python_file(self, db: &'db dyn Db) -> PythonFile<'db> {
        self.program_file(db).python_file(db)
    }

    pub fn scope(self, db: &'db dyn Db) -> ScopeId<'db> {
        self.file_scope(db).to_scope_id(db, self.program_file(db))
    }

    pub fn program(self, db: &'db dyn Db) -> Program<'db> {
        self.scope(db).program(db)
    }
}

/// The scope and source module shared by all the predicates for a single `*` import.
#[salsa::tracked(debug, heap_size=ruff_memory_usage::heap_size)]
pub struct StarImportContext<'db> {
    #[returns(copy)]
    pub scope: ScopeId<'db>,

    #[returns(copy)]
    pub referenced_file: ProgramFile<'db>,
}

// The Salsa heap is tracked separately.
impl get_size2::GetSize for StarImportContext<'_> {}

/// A "placeholder predicate" that is used to model the fact that the boundness of a (possible)
/// definition or declaration caused by a `*` import cannot be fully determined until type-
/// inference time. This is essentially the same as a standard reachability constraint, so we reuse
/// the [`Predicate`] infrastructure to model it.
///
/// To illustrate, say we have a module `exporter.py` like so:
///
/// ```py
/// if <condition>:
///     class A: ...
/// ```
///
/// and we have a module `importer.py` like so:
///
/// ```py
/// A = 1
///
/// from exporter import *
/// ```
///
/// Since we cannot know whether `<condition>` is true at semantic-index time, we record
/// a definition for `A` in `importer.py` as a result of the `from exporter import *` statement,
/// but place a predicate on it to record the fact that we don't yet know whether this definition
/// will be visible from all control-flow paths or not. Essentially, we model `importer.py` as
/// something similar to this:
///
/// ```py
/// A = 1
///
/// if <star_import_placeholder_predicate>:
///     from exporter import A
/// ```
///
/// At type-check time, the predicate is true if `A` is definitely bound in
/// `exporter.py`, false if it's unbound, and ambiguous if it's possibly bound.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
pub struct StarImportPlaceholderPredicate<'db> {
    pub import: StarImportContext<'db>,
    /// The imported symbol in the importing scope.
    pub symbol_id: ScopedSymbolId,
}

impl<'db> From<StarImportPlaceholderPredicate<'db>> for PredicateOrLiteral<'db> {
    fn from(predicate: StarImportPlaceholderPredicate<'db>) -> Self {
        PredicateOrLiteral::Predicate(Predicate {
            node: PredicateNode::StarImportPlaceholder(predicate),
            is_positive: true,
        })
    }
}

#[cfg(test)]
mod tests {
    use ruff_index::Idx;

    use super::{ReaderAtoms, ScopedPredicateId};

    fn id(index: usize) -> ScopedPredicateId {
        ScopedPredicateId::new(index)
    }

    /// `p or (q and r)`: the outer operation's reading atom `0` is closed before its last operand,
    /// which opens the inner operation's reading atom `2`
    #[test]
    fn an_operation_in_the_last_operand_is_ordered_above_the_enclosing_reading() {
        let mut atoms = ReaderAtoms::default();
        atoms.open(id(0));
        // the short-circuit of `p`
        atoms.close(id(0), id(2));
        atoms.open(id(2));
        atoms.close(id(2), id(4));
        let rank = |index| atoms.rank(id(index));
        // `p`'s short-circuit sits below the reading of its own operation
        assert!(rank(1) < rank(0));
        // the inner operation, and everything after it, sits above
        assert!(rank(0) < rank(2));
        assert!(rank(3) < rank(2));
        assert!(rank(2) < rank(4));
    }

    /// `(p and q) or r`: the inner operation in the first operand is closed while the enclosing
    /// one is still open
    #[test]
    fn an_operation_in_an_earlier_operand_is_ordered_below_the_enclosing_reading() {
        let mut atoms = ReaderAtoms::default();
        atoms.open(id(0));
        atoms.open(id(1));
        atoms.close(id(1), id(3));
        let ranks = |atoms: &ReaderAtoms| {
            (0..4)
                .map(|index| atoms.rank(id(index)))
                .collect::<Vec<_>>()
        };
        let before = ranks(&atoms);
        // the short-circuit of `p and q`
        atoms.close(id(0), id(4));
        let after = ranks(&atoms);
        let order = |ranks: &[_]| {
            let mut indices = (0..ranks.len()).collect::<Vec<_>>();
            indices.sort_by_key(|&index| &ranks[index]);
            indices
        };
        // closing a reading atom moves no atom past another
        assert_eq!(order(&before), order(&after));
        assert!(after[1] < after[0]);
        assert!(after[0] < atoms.rank(id(4)));
    }

    /// two reading atoms closed at the same predicate are ordered as they were opened
    #[test]
    fn readings_closed_together_keep_the_enclosing_one_above() {
        let mut atoms = ReaderAtoms::default();
        atoms.open(id(0));
        atoms.open(id(1));
        atoms.close(id(1), id(2));
        atoms.close(id(0), id(2));
        assert!(atoms.rank(id(1)) < atoms.rank(id(0)));
        assert!(atoms.rank(id(0)) < atoms.rank(id(2)));
    }
}
