//! # Reachability evaluation
//!
//! During semantic index building, we record so-called reachability constraints that keep track
//! of a set of conditions that need to apply in order for a certain statement or expression to
//! be reachable from the start of the scope. As an example, consider the following situation where
//! we have just processed an `if`-statement:
//! ```py
//! if test:
//!     <is this reachable?>
//! ```
//! In this case, we would record a reachability constraint of `test`, which would later allow us
//! to re-analyze the control flow during type-checking, once we actually know the static truthiness
//! of `test`. When evaluating a constraint, there are three possible outcomes: always true, always
//! false, or ambiguous. For a simple constraint like this, always-true and always-false correspond
//! to the case in which we can infer that the type of `test` is `Literal[True]` or `Literal[False]`.
//! In any other case, like if the type of `test` is `bool` or `Unknown`, we cannot statically
//! determine whether `test` is truthy or falsy, so the outcome would be "ambiguous".
//!
//!
//! ## Sequential constraints (ternary AND)
//!
//! Whenever control flow branches, we record reachability constraints. If we already have a
//! constraint, we create a new one using a ternary AND operation. Consider the following example:
//! ```py
//! if test1:
//!     if test2:
//!         <is this reachable?>
//! ```
//! Here, we would accumulate a reachability constraint of `test1 AND test2`. We can statically
//! determine that this position is *always* reachable only if both `test1` and `test2` are
//! always true. On the other hand, we can statically determine that this position is *never*
//! reachable if *either* `test1` or `test2` is always false. In any other case, we cannot
//! determine whether this position is reachable or not, so the outcome is "ambiguous". This
//! corresponds to a ternary *AND* operation in [Kleene] logic:
//!
//! ```text
//!       | AND          | always-false | ambiguous    | always-true  |
//!       |--------------|--------------|--------------|--------------|
//!       | always false | always-false | always-false | always-false |
//!       | ambiguous    | always-false | ambiguous    | ambiguous    |
//!       | always true  | always-false | ambiguous    | always-true  |
//! ```
//!
//!
//! ## Merged constraints (ternary OR)
//!
//! We also need to consider the case where control flow merges again. Consider a case like this:
//! ```py
//! def _():
//!     if test1:
//!         pass
//!     elif test2:
//!         pass
//!     else:
//!         return
//!
//!     <is this reachable?>
//! ```
//! Here, the first branch has a `test1` constraint, and the second branch has a `test2` constraint.
//! The third branch ends in a terminal statement [^1]. When we merge control flow, we need to consider
//! the reachability through either the first or the second branch. The current position is only
//! *definitely* unreachable if both `test1` and `test2` are always false. It is definitely
//! reachable if *either* `test1` or `test2` is always true. In any other case, we cannot statically
//! determine whether it is reachable or not. This operation corresponds to a ternary *OR* operation:
//!
//! ```text
//!       | OR           | always-false | ambiguous    | always-true  |
//!       |--------------|--------------|--------------|--------------|
//!       | always false | always-false | ambiguous    | always-true  |
//!       | ambiguous    | ambiguous    | ambiguous    | always-true  |
//!       | always true  | always-true  | always-true  | always-true  |
//! ```
//!
//! [^1]: What's actually happening here is that we merge all three branches using a ternary OR. The
//! third branch has a reachability constraint of `always-false`, and `t OR always-false` is equal
//! to `t` (see first column in that table), so it was okay to omit the third branch in the discussion
//! above.
//!
//!
//! ## Negation
//!
//! Control flow elements like `if-elif-else` or `match` statements can also lead to negated
//! constraints. For example, we record a constraint of `~test` for the `else` branch here:
//! ```py
//! if test:
//!     pass
//! else:
//!    <is this reachable?>
//! ```
//!
//! ## Explicit ambiguity
//!
//! In some cases, we explicitly record an “ambiguous” constraint. We do this when branching on
//! something that we cannot (or intentionally do not want to) analyze statically. `for` loops are
//! one example:
//! ```py
//! def _():
//!     for _ in range(2):
//!        return
//!
//!     <is this reachable?>
//! ```
//! If we would not record any constraints at the branching point, we would have an `always-true`
//! reachability for the no-loop branch, and a `always-true` reachability for the branch which enters
//! the loop. Merging those would lead to a reachability of `always-true OR always-true = always-true`,
//! i.e. we would consider the end of the scope to be unconditionally reachable, which is not correct.
//!
//! Recording an ambiguous constraint at the branching point modifies the constraints in both branches to
//! `always-true AND ambiguous = ambiguous`. Merging these two using OR correctly leads to `ambiguous` for
//! the end-of-scope reachability.
//!
//!
//! ## Reachability constraints and bindings
//!
//! To understand how reachability constraints apply to bindings in particular, consider the following
//! example:
//! ```py
//! x = <unbound>  # not a live binding for the use of x below, shadowed by `x = 1`
//! y = <unbound>  # reachability constraint: ~test
//!
//! x = 1  # reachability constraint: ~test
//! if test:
//!     x = 2  # reachability constraint: test
//!
//!     y = 2  # reachability constraint: test
//!
//! use(x)
//! use(y)
//! ```
//! Both the type and the boundness of `x` and `y` are affected by reachability constraints:
//!
//! ```text
//!       | `test` truthiness | type of `x`     | boundness of `y` |
//!       |-------------------|-----------------|------------------|
//!       | always false      | `Literal[1]`    | unbound          |
//!       | ambiguous         | `Literal[1, 2]` | possibly unbound |
//!       | always true       | `Literal[2]`    | bound            |
//! ```
//!
//! To achieve this, we apply reachability constraints retroactively to bindings that came before
//! the branching point. In the example above, the `x = 1` binding has a `test` constraint in the
//! `if` branch, and a `~test` constraint in the implicit `else` branch. Since it is shadowed by
//! `x = 2` in the `if` branch, we are only left with the `~test` constraint after control flow
//! has merged again.
//!
//! For live bindings, the reachability constraint therefore refers to the following question:
//! Is the binding reachable from the start of the scope, and is there a control flow path from
//! that binding to a use of that symbol at the current position?
//!
//! In the example above, `x = 1` is always reachable, but that binding can only reach the use of
//! `x` at the current position if `test` is falsy.
//!
//! To handle boundness correctly, we also add implicit `y = <unbound>` bindings at the start of
//! the scope. This allows us to determine whether a symbol is definitely bound (if that implicit
//! `y = <unbound>` binding is not visible), possibly unbound (if the reachability constraint
//! evaluates to `Ambiguous`), or definitely unbound (in case the `y = <unbound>` binding is
//! always visible).
//!
//!
//! ### Representing formulas
//!
//! Given everything above, we can represent a reachability constraint as a _ternary formula_. This
//! is like a boolean formula (which maps several true/false variables to a single true/false
//! result), but which allows the third "ambiguous" value in addition to "true" and "false".
//!
//! [_Binary decision diagrams_][bdd] (BDDs) are a common way to represent boolean formulas when
//! doing program analysis. We extend this to a _ternary decision diagram_ (TDD) to support
//! ambiguous values.
//!
//! A TDD is a graph, and a ternary formula is represented by a node in this graph. There are three
//! possible leaf nodes representing the "true", "false", and "ambiguous" constant functions.
//! Interior nodes consist of a ternary variable to evaluate, and outgoing edges for whether the
//! variable evaluates to true, false, or ambiguous.
//!
//! Our TDDs are _reduced_ and _ordered_ (as is typical for BDDs).
//!
//! An ordered TDD means that variables appear in the same order in all paths within the graph.
//!
//! A reduced TDD means two things: First, we intern the graph nodes, so that we only keep a single
//! copy of interior nodes with the same contents. Second, we eliminate any nodes that are "noops",
//! where the "true" and "false" outgoing edges lead to the same node. (This implies that it
//! doesn't matter what value that variable has when evaluating the formula, and we can leave it
//! out of the evaluation chain completely.)
//!
//! Reduced and ordered decision diagrams are _normal forms_, which means that two equivalent
//! formulas (which have the same outputs for every combination of inputs) are represented by
//! exactly the same graph node. (Because of interning, this is not _equal_ nodes, but _identical_
//! ones.) That means that we can compare formulas for equivalence in constant time, and in
//! particular, can check whether a reachability constraint is statically always true or false,
//! regardless of any Python program state, by seeing if the constraint's formula is the "true" or
//! "false" leaf node.
//!
//! [Kleene]: <https://en.wikipedia.org/wiki/Three-valued_logic#Kleene_and_Priest_logics>
//! [bdd]: https://en.wikipedia.org/wiki/Binary_decision_diagram

use crate::ProgramEnvironment;
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use crate::types::context_sensitive::case_name_pattern_type;
use crate::types::creation;
use crate::types::exceptions;
use crate::types::function::KnownFunction;
use crate::types::narrow::pattern_subject_type;
use crate::types::normal_completion::{body_recovered_call_returns, nested_call_returns};
use crate::{
    Db,
    dunder_all::dunder_all_names,
    place::{
        DefinedPlace, Definedness, ModuleGlobals, Place, RequiresExplicitReExport, imported_symbol,
    },
    types::{
        CallableType, ComparisonSoundnessPolicy, EnumClassLiteral, IntersectionType,
        KnownInstanceType, NarrowingConstraint, SpecialFormType, TruthinessAnalyzer, Type,
        TypeContext, UnionType, class_pattern_coverage_target, definite_match_pattern_type,
        definite_match_pattern_type_for_subject, equality_truthiness, expand_type,
        infer_expression_types_in, infer_narrowing_constraints, infer_predicate_truthiness,
        infer_same_file_expression_type_in, mapping_pattern_type,
        narrow::failed_match_guard_constraint_in, pattern_binding_fallthrough_type,
        same_enum_or_pattern_type, sequence_pattern_type_builder, singleton_pattern_type,
    },
};
use ruff_db::parsed::parsed_module;
use ruff_index::{Idx, IndexSlice};
use ruff_python_ast as ast;
use ruff_python_ast::NodeIndex;
use ruff_python_ast::find_node::covering_node;
use ruff_python_ast::name::Name;
use ruff_text_size::{Ranged, TextRange};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use ty_python_core::{
    BindingWithConstraints, DeclarationWithConstraint, DeclarationsIterator, EvaluationMode,
    FileScopeId, NarrowingEvaluator, PredicateNarrowingTargets, ProgramFile, ScopedDefinitionId,
    SemanticIndex, Truthiness, UseDefMap,
    definition::{Definition, DefinitionKind, DefinitionState},
    expression::{Expression, ExpressionContext, ExpressionKind},
    narrowing_constraints::{
        InteriorNode as NarrowingNode, NarrowingConstraints, ScopedNarrowingConstraint,
    },
    place::ScopedPlaceId,
    place_table,
    predicate::{
        CallableAndCallExpr, CheckpointCause, PatternPredicate, PatternPredicateKind, Predicate,
        PredicateNode, ScopedPredicateId,
    },
    reachability_constraints::{
        InteriorNode, ReachabilityConstraints, ScopedReachabilityConstraintId,
    },
    scope::ScopeId,
    semantic_index, use_def_map,
};

/// Controls whether the inferred match subject type is expanded before narrowing it by preceding
/// patterns and guards.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum PatternSubjectExpansion {
    /// Use the inferred subject type directly when inferring pattern bindings.
    Raw,
    /// Expand the subject into a union of possible subtypes when analyzing pattern reachability.
    /// If the subject cannot be expanded, use its inferred type directly.
    Expanded,
}

/// Return the subject type reaching this case, as the reading of `env` reads it.
///
/// The preceding case's cached result already accounts for its pattern and guard. Reusing
/// it avoids repeatedly distributing the same intersections.
pub(crate) fn type_narrowed_by_previous_patterns<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    predicate: PatternPredicate<'db>,
    expansion: PatternSubjectExpansion,
) -> Type<'db> {
    let Some(previous) = predicate.previous_predicate(db) else {
        let subject_ty = pattern_subject_type(db, env, predicate.subject(db));
        return match expansion {
            PatternSubjectExpansion::Raw => subject_ty,
            PatternSubjectExpansion::Expanded => expand_type(db, env, subject_ty)
                .map(|types| UnionType::from_elements(db, env, types))
                .unwrap_or(subject_ty),
        };
    };
    type_narrowed_after_pattern_in(db, env, previous, expansion)
}

/// [`type_narrowed_after_pattern`] as the reading of `env` reads it, see
/// [`creation::reads_own`]
pub(crate) fn type_narrowed_after_pattern_in<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    predicate: PatternPredicate<'db>,
    expansion: PatternSubjectExpansion,
) -> Type<'db> {
    if creation::reads_own(db, env, || creation::pattern_reading(db, predicate)) {
        creation_type_narrowed_after_pattern(db, predicate, expansion)
    } else {
        type_narrowed_after_pattern(db, predicate, expansion)
    }
}

/// the environment of the ordinary reading of `predicate`
fn pattern_env<'db>(db: &'db dyn Db, predicate: PatternPredicate<'db>) -> ProgramEnvironment<'db> {
    ProgramEnvironment::from_scope(predicate.scope(db))
}

/// the environment of the creation reading `predicate` is matched in
fn creation_pattern_env<'db>(
    db: &'db dyn Db,
    predicate: PatternPredicate<'db>,
) -> ProgramEnvironment<'db> {
    creation::reading_env(
        db,
        predicate.scope(db).program(db),
        creation::pattern_reading(db, predicate),
    )
}

/// Return the type of the match subject that can reach the next case.
///
/// This includes values that failed the pattern and values that matched it but failed the guard.
/// After the last case, these are the values the `match` may leave unhandled.
///
/// Reachability analysis can reuse this result for an unguarded case when checking whether the
/// pattern covers every remaining value.
///
/// The query key excludes the inferred subject type, which can change during a cycle through a
/// pattern capture. Inferring it within the query lets Salsa recognize and normalize that cycle.
#[salsa::tracked(
    returns(copy),
    cycle_initial = |_, id, _, _, _| Type::divergent(id),
    cycle_fn = |db: &'db dyn Db, cycle, previous: &Type<'db>, result: Type<'db>, predicate: PatternPredicate<'db>, _| {
        result.cycle_normalized(db, &pattern_env(db, predicate), *previous, cycle)
    },
    heap_size = ruff_memory_usage::heap_size
)]
pub(crate) fn type_narrowed_after_pattern<'db>(
    db: &'db dyn Db,
    predicate: PatternPredicate<'db>,
    expansion: PatternSubjectExpansion,
) -> Type<'db> {
    type_narrowed_after_pattern_with(db, &pattern_env(db, predicate), predicate, expansion)
}

/// [`type_narrowed_after_pattern`] in the creation reading `predicate` is matched in
#[salsa::tracked(
    returns(copy),
    cycle_initial = |_, id, _, _, _| Type::divergent(id),
    cycle_fn = |db: &'db dyn Db, cycle, previous: &Type<'db>, result: Type<'db>, predicate: PatternPredicate<'db>, _| {
        result.cycle_normalized(db, &creation_pattern_env(db, predicate), *previous, cycle)
    },
    heap_size = ruff_memory_usage::heap_size
)]
fn creation_type_narrowed_after_pattern<'db>(
    db: &'db dyn Db,
    predicate: PatternPredicate<'db>,
    expansion: PatternSubjectExpansion,
) -> Type<'db> {
    type_narrowed_after_pattern_with(
        db,
        &creation_pattern_env(db, predicate),
        predicate,
        expansion,
    )
}

fn type_narrowed_after_pattern_with<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    predicate: PatternPredicate<'db>,
    expansion: PatternSubjectExpansion,
) -> Type<'db> {
    let checkpoint = match expansion {
        PatternSubjectExpansion::Raw => predicate.binding_checkpoint(db),
        PatternSubjectExpansion::Expanded => predicate.reachability_checkpoint(db),
    };
    if let Some(checkpoint) = checkpoint {
        // Cache the result for this earlier case so the recursion below can stop at the
        // checkpoint, limiting stack depth.
        type_narrowed_after_pattern_in(db, env, checkpoint, expansion);
    }
    let incoming = type_narrowed_by_previous_patterns(db, env, predicate, expansion);
    let on_pattern_failure = type_narrowed_by_pattern(db, env, predicate, incoming);

    // If pattern failure already leaves the entire incoming type, guard failure cannot add any
    // more values. Skipping guard inference also avoids cycles through the subject or a capture.
    if on_pattern_failure == incoming {
        return incoming;
    }
    let Some(guard) = predicate.guard(db) else {
        return on_pattern_failure;
    };

    match predicate_truthiness_in(db, env, guard) {
        Truthiness::AlwaysTrue => on_pattern_failure,
        Truthiness::Ambiguous
            if let Some(constraint) = failed_match_guard_constraint_in(db, env, guard) =>
        {
            // The next case gets values that failed the pattern or its guard. We can narrow the
            // whole incoming type by the failed guard because the union already includes every
            // value that skipped the guard.
            let on_guard_failure = apply_accumulated_narrowing(db, env, incoming, Some(constraint));
            UnionType::from_two_elements(db, env, on_pattern_failure, on_guard_failure)
        }
        Truthiness::AlwaysFalse | Truthiness::Ambiguous | Truthiness::Uninhabited => incoming,
    }
}

/// Narrow `subject_ty` by a match pattern.
///
/// If the case has no guard, or its guard is always true, the result is the subject type remaining
/// after the case.
///
/// The callers cache the narrowed subject type and pattern reachability. While tracking this
/// function separately might seem useful for caching, it can create a new query whenever a cyclic
/// subject type changes, introducing fresh recursive markers on every iteration.
fn type_narrowed_by_pattern<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    predicate: PatternPredicate<'db>,
    subject_ty: Type<'db>,
) -> Type<'db> {
    pattern_binding_fallthrough_type(db, env, predicate.kind(db), subject_ty)
}

/// Return the enum class and canonical member names represented by an enum-literal subject type.
///
/// This succeeds only when the subject is a single enum literal, a union of enum literals from the
/// same enum class, or a type alias to either form. Aliases for enum members are normalized to the
/// canonical member name so patterns can be compared by member identity.
fn enum_literal_subject_names<'db>(
    db: &'db dyn Db,
    subject_ty: Type<'db>,
) -> Option<(EnumClassLiteral<'db>, FxHashSet<Name>)> {
    fn add_enum_literal<'db>(
        db: &'db dyn Db,
        enum_class: &mut Option<EnumClassLiteral<'db>>,
        names: &mut FxHashSet<Name>,
        ty: Type<'db>,
    ) -> Option<()> {
        let enum_literal = ty.as_enum_literal()?;
        let class = enum_literal.enum_class_literal(db);

        if let Some(existing_class) = *enum_class {
            if existing_class != class {
                return None;
            }
        } else {
            *enum_class = Some(class);
        }

        let name = enum_literal.name(db);
        let canonical_name = class.resolve_member(db, name)?;
        names.insert(canonical_name.clone());
        Some(())
    }

    let mut enum_class = None;
    let mut names = FxHashSet::default();

    match subject_ty {
        Type::LiteralValue(_) => {
            add_enum_literal(db, &mut enum_class, &mut names, subject_ty)?;
        }
        Type::Union(union) => {
            for element in union.elements(db) {
                add_enum_literal(db, &mut enum_class, &mut names, *element)?;
            }
        }
        Type::TypeAlias(alias) => {
            return enum_literal_subject_names(db, alias.value_type(db));
        }
        _ => return None,
    }

    Some((enum_class?, names))
}

/// Return the canonical enum-member name matched by a single value pattern.
///
/// This recognizes patterns like `case Color.RED:` only when the pattern expression is
/// an enum member belonging to the expected enum class. Enum aliases are resolved to their
/// canonical member names before returning.
fn enum_member_pattern_name<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    enum_class: EnumClassLiteral<'db>,
    kind: &PatternPredicateKind<'db>,
) -> Option<Name> {
    let value_ty = definite_match_pattern_type(db, env, kind);
    let enum_literal = value_ty.as_enum_literal()?;
    if enum_literal.enum_class_literal(db) != enum_class {
        return None;
    }

    let name = enum_literal.name(db);
    let canonical_name = enum_class.resolve_member(db, name)?;
    Some(canonical_name.clone())
}

struct EnumMemberPatternCoverage {
    /// Enum members that this pattern definitely matches.
    definitely_matched: FxHashSet<Name>,
    /// Whether the collected coverage is known to represent every possible matching enum member.
    is_exact: bool,
}

/// Returns enum-member coverage evidence for a pattern.
///
/// This recognizes patterns like `case Color.RED | Color.GREEN` when the pattern
/// belongs to the expected enum class. Enum aliases are resolved to their canonical member names
/// before returning. A pattern with additional alternatives such as `Color.GREEN | Color()`
/// produces only a lower bound: it definitely matches `Color.GREEN`, but can match other members.
fn enum_member_pattern_coverage<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    enum_class: EnumClassLiteral<'db>,
    kind: &PatternPredicateKind<'db>,
) -> EnumMemberPatternCoverage {
    let mut coverage = EnumMemberPatternCoverage {
        definitely_matched: FxHashSet::default(),
        is_exact: true,
    };
    match kind {
        PatternPredicateKind::Or(alts) => {
            for alt in alts {
                let alt_coverage = enum_member_pattern_coverage(db, env, enum_class, alt);
                coverage
                    .definitely_matched
                    .extend(alt_coverage.definitely_matched);
                coverage.is_exact &= alt_coverage.is_exact;
            }
        }
        PatternPredicateKind::As(Some(inner), _) => {
            return enum_member_pattern_coverage(db, env, enum_class, inner);
        }
        _ => {
            if let Some(name) = enum_member_pattern_name(db, env, enum_class, kind) {
                coverage.definitely_matched.insert(name);
            } else {
                coverage.is_exact = false;
            }
        }
    }
    coverage
}

/// Determine whether a pattern matches all, some, or none of the remaining enum literals.
///
/// `subject_ty` already accounts for earlier patterns and guards. The current guard has its own
/// predicate, so even when the pattern matches every remaining member, the guard can still fail.
///
/// Return `Some(Truthiness::Ambiguous)` if the pattern matches some but not all remaining members.
/// Return `None` to use the general analysis when member names alone cannot establish coverage.
fn analyze_enum_literal_union_pattern_predicate<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    kind: &PatternPredicateKind<'db>,
    subject_ty: Type<'db>,
) -> Option<Truthiness> {
    let (enum_class, remaining_names) = enum_literal_subject_names(db, subject_ty)?;
    let current_coverage = enum_member_pattern_coverage(db, env, enum_class, kind);
    let current_names = &current_coverage.definitely_matched;
    if current_names.is_empty() {
        return None;
    }

    if remaining_names.is_subset(current_names) {
        Some(Truthiness::AlwaysTrue)
    } else if current_coverage.is_exact {
        if remaining_names.is_disjoint(current_names) {
            Some(Truthiness::AlwaysFalse)
        } else {
            Some(Truthiness::Ambiguous)
        }
    } else {
        None
    }
}

/// Analyze a pattern predicate to determine its static truthiness, as the reading of `env` reads
/// it, see [`creation::reads_own`].
pub(crate) fn analyze_pattern_predicate_in<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    predicate: PatternPredicate<'db>,
) -> Truthiness {
    if creation::reads_own(db, env, || creation::pattern_reading(db, predicate)) {
        creation_analyze_pattern_predicate(db, predicate)
    } else {
        analyze_pattern_predicate(db, predicate)
    }
}

/// Analyze a pattern predicate to determine its static truthiness.
///
/// This is a Salsa tracked function to enable memoization. Without memoization, for a match
/// statement with N cases where each case references the subject (e.g., `self`), we would
/// re-analyze each pattern O(N) times (once per reference), leading to O(N²) total work.
/// With memoization, each pattern is analyzed exactly once.
#[salsa::tracked(
    returns(copy),
    cycle_initial = |_, _, _, _| Truthiness::Ambiguous,
    heap_size = get_size2::GetSize::get_heap_size
)]
pub(crate) fn analyze_pattern_predicate<'db>(
    db: &'db dyn Db,
    predicate: PatternPredicate<'db>,
) -> Truthiness {
    analyze_pattern_predicate_with(db, &pattern_env(db, predicate), predicate)
}

/// [`analyze_pattern_predicate`] in the creation reading `predicate` is matched in
#[salsa::tracked(
    returns(copy),
    cycle_initial = |_, _, _, _| Truthiness::Ambiguous,
    heap_size = get_size2::GetSize::get_heap_size
)]
fn creation_analyze_pattern_predicate<'db>(
    db: &'db dyn Db,
    predicate: PatternPredicate<'db>,
) -> Truthiness {
    analyze_pattern_predicate_with(db, &creation_pattern_env(db, predicate), predicate)
}

fn analyze_pattern_predicate_with<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    predicate: PatternPredicate<'db>,
) -> Truthiness {
    let narrowed_subject_ty =
        type_narrowed_by_previous_patterns(db, env, predicate, PatternSubjectExpansion::Expanded);

    // No value reaches this case. Treating the pattern as always false would let control flow
    // fall through to the next case or past the end of the match.
    if narrowed_subject_ty.is_never() {
        return Truthiness::Uninhabited;
    }

    if let Some(truthiness) = analyze_enum_literal_union_pattern_predicate(
        db,
        env,
        predicate.kind(db),
        narrowed_subject_ty,
    ) {
        return truthiness;
    }

    // Consider a case where we match on a subject type of `Self` with an upper bound of `Answer`,
    // where `Answer` is a {YES, NO} enum. After a previous pattern matching on `NO`, the narrowed
    // subject type is `Self & ~Literal[NO]`. This type is *not* equivalent to `Literal[YES]`,
    // because `Self` could also specialize to `Literal[NO]` or `Never`, making the intersection
    // empty. However, if the current pattern matches on `YES`, the *next* narrowed subject type
    // will be `Self & ~Literal[NO] & ~Literal[YES]`, which *is* always equivalent to `Never`. This
    // means that subsequent patterns can never match. And we know that if we reach this point,
    // the current pattern will have to match. We return `AlwaysTrue` here, since the call to
    // `analyze_single_pattern_predicate_kind` below would return `Ambiguous` in this case.
    // This check concerns the pattern itself. The cached type after the case also accounts for
    // its guard and may therefore retain values matched by the pattern.
    let next_narrowed_subject_ty = if predicate.guard(db).is_none() {
        type_narrowed_after_pattern_in(db, env, predicate, PatternSubjectExpansion::Expanded)
    } else {
        type_narrowed_by_pattern(db, env, predicate, narrowed_subject_ty)
    };
    if next_narrowed_subject_ty.is_never() {
        return Truthiness::AlwaysTrue;
    }

    let truthiness = analyze_single_pattern_predicate_kind(
        db,
        env,
        predicate.kind(db),
        narrowed_subject_ty,
        None,
    );

    if truthiness == Truthiness::AlwaysTrue && predicate.guard(db).is_some() {
        // Fall back to ambiguous, the guard might change the result.
        // TODO: actually analyze guard truthiness
        Truthiness::Ambiguous
    } else {
        truthiness
    }
}

/// AND a new optional narrowing constraint with an accumulated one.
fn accumulate_constraint<'db>(
    accumulated: Option<NarrowingConstraint<'db>>,
    new: Option<NarrowingConstraint<'db>>,
) -> Option<NarrowingConstraint<'db>> {
    match (accumulated, new) {
        (Some(acc), Some(new_c)) => Some(new_c.merge_constraint_and(acc)),
        (None, Some(new_c)) => Some(new_c),
        (Some(acc), None) => Some(acc),
        (None, None) => None,
    }
}

/// Whether reachability is evaluated within the scope or for a successful import.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash, get_size2::GetSize)]
pub(crate) enum ReachabilityMode {
    Local,
    Imported,
}

impl ReachabilityMode {
    fn assumptions<'db>(self, db: &'db dyn Db, scope: ScopeId<'db>) -> &'db [Option<bool>] {
        match self {
            Self::Local => &[],
            Self::Imported => module_initialization_predicates(db, scope),
        }
    }
}

const NON_TERMINAL_CALL_CHUNK_SIZE: usize = 16;
const REACHABILITY_CHECKPOINT_INTERVAL: u32 = 8;
const INITIAL_CHECKPOINT_MASK: u32 = !(REACHABILITY_CHECKPOINT_INTERVAL - 1);
const CHECKPOINT_MASK_SHIFT: u32 = 3;
const NARROWING_EVALUATION_CHECKPOINT_INTERVAL: usize = 8;

fn predicate_scope<'db>(db: &'db dyn Db, predicate: &Predicate<'db>) -> ScopeId<'db> {
    match predicate.node {
        PredicateNode::Expression(expression)
        | PredicateNode::ContextManagerSuppresses { expression, .. } => expression.scope(db),
        PredicateNode::IsNonTerminalCall(call) | PredicateNode::AssertsCall(call) => {
            call.callable(db).scope(db)
        }
        PredicateNode::Pattern(pattern) => pattern.scope(db),
        PredicateNode::FlowAlternative(scope) => scope,
        PredicateNode::SubjectElementPattern(subject_element) => subject_element.pattern.scope(db),
        PredicateNode::IsNonEmptyIterable(expression) => expression.scope(db),
        PredicateNode::StarImportPlaceholder(star_import) => star_import.import.scope(db),
        PredicateNode::CaseNameCapture(capture) => capture.kind(db).scope,
        PredicateNode::ReadAsType { scope, .. } => scope,
    }
}

/// Infers complete blocks of call predicates at or before the given predicate, in source order.
///
/// Predicate IDs are assigned in source order, but the decision diagrams intentionally order
/// predicates in reverse to reduce their size. Inferring a later call can depend on the
/// reachability of all preceding calls, which otherwise creates a deeply recursive Salsa query
/// chain. Inferring the expressions in source order turns that chain into cache lookups while
/// preserving normal reachability and narrowing during every inference.
///
/// Because calls are selected by predicate indices rather than graph reachability, branch-heavy
/// code can cause earlier calls to be cached from branches that this evaluation would not otherwise
/// visit.
/// A demand-driven graph walk could avoid that work, but would require a more complex work list. We
/// accept the broader eager pass because it keeps the ordering simple, and checking a scope will
/// typically exercise most of its predicates eventually.
///
/// Reentrant analysis is handled by Salsa cycle recovery on the cached-range queries. The final
/// incomplete block is left for the reachability walk: it can add at most 15 nested call queries,
/// and analyzing it eagerly would bypass the range query's cycle recovery and could introduce a
/// divergent inference cycle. For large scopes, the decision to warm calls depends only on the
/// structure of the constraint, so every thread takes the same path. A condition whose branches
/// are all terminals has no call prefix to warm unless it is itself a statement call. Small
/// scopes evaluate calls on demand because their reverse call chains are already bounded.
fn analyze_non_terminal_calls_up_to_predicate<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
    predicates: &IndexSlice<ScopedPredicateId, Predicate<'db>>,
    root: InteriorNode,
) {
    if predicates.len() <= NON_TERMINAL_CALL_CHUNK_SIZE
        || root.atom().index() + 1 < NON_TERMINAL_CALL_CHUNK_SIZE
    {
        return;
    }

    let root_predicate = root.atom();
    if !matches!(
        predicates[root_predicate].node,
        PredicateNode::IsNonTerminalCall(_)
    ) && [root.if_true(), root.if_false(), root.if_ambiguous()]
        .into_iter()
        .all(|id| terminal_reachability(id).is_some())
    {
        // No branch of this constraint can visit a statement-call predicate. If inferring
        // the condition itself needs earlier calls, their own reachability walks warm them.
        return;
    }
    let call_predicates = non_terminal_call_predicates(db, scope);
    if call_predicates.len() <= NON_TERMINAL_CALL_CHUNK_SIZE {
        return;
    }

    let call_count = call_predicates.partition_point(|predicate| *predicate <= root_predicate);
    let mut start = 0;
    // Leave the incomplete final block demand-driven. Its reverse dependency chain is bounded by
    // the block size, and every eagerly analyzed call remains behind a recoverable range query.
    let mut remaining = call_count / NON_TERMINAL_CALL_CHUNK_SIZE;
    while remaining > 0 {
        let level = remaining.ilog2();
        let length = 1 << level;
        analyze_non_terminal_call_range(db, scope, level, start >> level);
        start += length;
        remaining -= length;
    }
}

/// Returns the statement-call predicates for `scope` in source order.
///
/// This tracked index is used only once a scope has more than [`NON_TERMINAL_CALL_CHUNK_SIZE`]
/// predicates. Smaller scopes never need to warm a call prefix.
#[salsa::tracked(returns(deref), heap_size = get_size2::GetSize::get_heap_size)]
fn non_terminal_call_predicates<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
) -> Box<[ScopedPredicateId]> {
    use_def_map(db, scope)
        .predicates()
        .iter_enumerated()
        .filter_map(|(id, predicate)| {
            matches!(predicate.node, PredicateNode::IsNonTerminalCall(_)).then_some(id)
        })
        .collect()
}

fn analyze_non_terminal_calls<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    predicates: &IndexSlice<ScopedPredicateId, Predicate<'db>>,
    call_predicates: &[ScopedPredicateId],
) {
    for id in call_predicates {
        analyze_single(db, env, &predicates[*id]);
    }
}

/// Analyzes a power-of-two range of call-predicate blocks in source order.
///
/// Calls at or before a predicate can be split into these canonical ranges, which later
/// expression-inference queries can reuse. Splitting ranges in half keeps the Salsa query stack
/// logarithmic even when a request covers thousands of calls. Each leaf handles multiple calls
/// iteratively to avoid retaining a Salsa argument and query result for every individual predicate.
///
/// Analyzing a call can re-enter reachability through expression inference and request this same
/// range. Recovery is a no-op because the range only warms call queries; any call still needed for
/// reachability is evaluated directly by the decision-diagram walk.
#[salsa::tracked(
    returns(copy),
    cycle_initial = |_, _, _, _, _, _| (),
    heap_size = get_size2::GetSize::get_heap_size
)]
fn analyze_non_terminal_call_range<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
    level: u32,
    index: usize,
) {
    if level == 0 {
        let env = ProgramEnvironment::from_scope(scope);
        let use_def = use_def_map(db, scope);
        let call_predicates = non_terminal_call_predicates(db, scope);
        let start = index * NON_TERMINAL_CALL_CHUNK_SIZE;
        let end = start + NON_TERMINAL_CALL_CHUNK_SIZE;
        analyze_non_terminal_calls(db, &env, use_def.predicates(), &call_predicates[start..end]);
        return;
    }

    let child_index = index * 2;
    analyze_non_terminal_call_range(db, scope, level - 1, child_index);
    analyze_non_terminal_call_range(db, scope, level - 1, child_index + 1);
}

/// Evaluates a reachability constraint, first caching complete blocks of statement calls up to its
/// root predicate when the scope has many calls.
///
/// Large scopes reuse canonical call ranges and sparse decision-diagram checkpoints; small scopes
/// retain the direct evaluation path without creating either cached index.
fn evaluate_reachability_constraint<'db>(
    db: &'db dyn Db,
    constraints: &ReachabilityConstraints,
    predicates: &IndexSlice<ScopedPredicateId, Predicate<'db>>,
    id: ScopedReachabilityConstraintId,
    cache: Option<&ReachabilityEvaluationCache<'db>>,
) -> Truthiness {
    evaluate_reachability_constraint_reading(
        db,
        constraints,
        predicates,
        id,
        cache,
        cache.map(|cache| cache as &dyn ReadsAsType<'db>),
    )
}

/// basedpython: [`evaluate_reachability_constraint`], reading the boolean operations
/// `reads_as_type` says the checker read as type expressions as types
fn evaluate_reachability_constraint_reading<'db>(
    db: &'db dyn Db,
    constraints: &ReachabilityConstraints,
    predicates: &IndexSlice<ScopedPredicateId, Predicate<'db>>,
    id: ScopedReachabilityConstraintId,
    cache: Option<&ReachabilityEvaluationCache<'db>>,
    reads_as_type: Option<&dyn ReadsAsType<'db>>,
) -> Truthiness {
    if let Some(reachability) = terminal_reachability(id) {
        return reachability;
    }

    let root = constraints.get_interior_node(id);
    // The primary graph belongs to the scope that created the cache. Only look up
    // the scope from the predicate when evaluating a different graph.
    let evaluator =
        PredicateEvaluator::for_graph(predicates, constraints, cache).reading(reads_as_type);
    let scope = if let Some(cache) = evaluator.cache {
        debug_assert_eq!(
            cache.primary_scope,
            predicate_scope(db, &predicates[root.atom()])
        );
        cache.primary_scope
    } else {
        predicate_scope(db, &predicates[root.atom()])
    };
    // Warming the local call cache would infer calls we can assume returned.
    // Predicates that still need inference use ordinary local flow analysis.
    if evaluator.mode() == ReachabilityMode::Local {
        // in a `.by` file the root can be a reading atom, ordered below atoms with greater ids,
        // but the calls of statements never sit inside an operand, so none is ordered below it
        analyze_non_terminal_calls_up_to_predicate(db, scope, predicates, root);
    }

    evaluate_reachability_path(
        db,
        scope,
        constraints,
        evaluator,
        id,
        INITIAL_CHECKPOINT_MASK,
        None,
    )
    .resolve(db, scope, constraints, evaluator, None)
}

/// basedpython: the reachability of `id` with each boolean operation gating it read as a value,
/// as an evaluation answering no reading does ([`analyze_predicate`]), and every other atom left
/// undecided, so `Ambiguous` unless the readings alone decide it
///
/// a `.by` operand is gated on its short-circuit or on its operation being read as a type, so
/// the walrus in `0 and (y := "s")` is reached under a reading atom alone, where in python the
/// literal `0` already makes the gate `ALWAYS_FALSE`
pub(crate) fn reachability_by_readings(
    constraints: &ReachabilityConstraints,
    predicates: &IndexSlice<ScopedPredicateId, Predicate<'_>>,
    id: ScopedReachabilityConstraintId,
) -> Truthiness {
    let mut pending = vec![id];
    let mut seen = FxHashSet::default();
    let mut reached = None;
    while let Some(id) = pending.pop() {
        if !seen.insert(id) {
            continue;
        }
        if let Some(reachability) = terminal_reachability(id) {
            if reached.is_some_and(|reached| reached != reachability) {
                return Truthiness::Ambiguous;
            }
            reached = Some(reachability);
            continue;
        }
        let node = constraints.get_interior_node(id);
        let predicate = &predicates[node.atom()];
        if matches!(predicate.node, PredicateNode::ReadAsType { .. }) {
            pending.push(if predicate.is_positive {
                node.if_false()
            } else {
                node.if_true()
            });
        } else {
            pending.extend([node.if_true(), node.if_ambiguous(), node.if_false()]);
        }
    }
    reached.unwrap_or(Truthiness::Ambiguous)
}

fn terminal_reachability(id: ScopedReachabilityConstraintId) -> Option<Truthiness> {
    match id {
        ScopedReachabilityConstraintId::ALWAYS_TRUE => Some(Truthiness::AlwaysTrue),
        ScopedReachabilityConstraintId::AMBIGUOUS => Some(Truthiness::Ambiguous),
        ScopedReachabilityConstraintId::ALWAYS_FALSE => Some(Truthiness::AlwaysFalse),
        _ => None,
    }
}

#[derive(Default, Clone, Copy)]
struct CheckpointBoundary {
    visited: u32,
    lower_bound: u32,
}

impl CheckpointBoundary {
    /// Selects the first predicate below an aligned boundary. Predicate IDs decrease along
    /// every path, so nearby walks can share a checkpoint even when simplification leaves
    /// gaps in the IDs. Choose the boundary after a short prefix to avoid caching short paths.
    fn crossed(&mut self, predicate: ScopedPredicateId, mask: u32) -> bool {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "ScopedPredicateId stores a u32"
        )]
        let index = predicate.index() as u32;
        self.visited += 1;
        if self.visited == REACHABILITY_CHECKPOINT_INTERVAL {
            self.lower_bound = index & mask;
        }
        index < self.lower_bound
    }
}

/// A segment can finish the evaluation or leave a single suffix for its caller to resolve.
#[derive(Debug, Clone, Copy, PartialEq, Eq, get_size2::GetSize)]
enum ReachabilitySegment {
    Complete(Truthiness),
    Continue {
        id: ScopedReachabilityConstraintId,
        mask: u32,
    },
}

impl ReachabilitySegment {
    /// finishes the evaluation, taking each suffix from its checkpoint where `predicates` reads
    /// every boolean operation the checkpoint's walk answered as a value, and walking it here
    /// otherwise. `readings` collects the reading atoms answered in the checkpoints taken
    fn resolve<'db>(
        mut self,
        db: &'db dyn Db,
        scope: ScopeId<'db>,
        constraints: &ReachabilityConstraints,
        predicates: PredicateEvaluator<'_, 'db>,
        mut readings: Option<&mut Vec<ScopedPredicateId>>,
    ) -> Truthiness {
        loop {
            match self {
                Self::Complete(result) => return result,
                Self::Continue { id, mask } => {
                    let mode = predicates.mode();
                    let checkpoint = evaluate_reachability_checkpoint(db, scope, id, mask, mode);
                    let key = CheckpointKey::Reachability {
                        scope,
                        id,
                        mask,
                        mode,
                    };
                    self = if predicates.reads_each_as_value(db, key, &checkpoint.readings) {
                        if let Some(readings) = readings.as_deref_mut() {
                            readings.extend_from_slice(&checkpoint.readings);
                        }
                        checkpoint.segment
                    } else {
                        evaluate_reachability_path(
                            db,
                            scope,
                            constraints,
                            predicates,
                            id,
                            mask,
                            readings.as_deref_mut(),
                        )
                    };
                }
            }
        }
    }
}

/// basedpython: a checkpointed segment, and the reading atoms its walk answered, each reading its
/// operation as a value
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
struct CheckpointSegment {
    segment: ReachabilitySegment,
    readings: Box<[ScopedPredicateId]>,
}

/// basedpython: a checkpoint, by the arguments of its query
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum CheckpointKey<'db> {
    /// the segment starting from `id` with `mask` in `scope`'s reachability diagram, evaluated
    /// in `mode`
    Reachability {
        scope: ScopeId<'db>,
        id: ScopedReachabilityConstraintId,
        mask: u32,
        mode: ReachabilityMode,
    },
    /// the suffix from `constraint` in `scope`'s narrowing diagram, narrowing `place` from
    /// `base_ty`, evaluated in `mode`
    Narrowing {
        scope: ScopeId<'db>,
        place: ScopedPlaceId,
        constraint: ScopedNarrowingConstraint,
        base_ty: Type<'db>,
        mode: ReachabilityMode,
    },
}

/// basedpython: the boolean operation `predicate` reads, if it is a reading atom
fn reading_operation(predicate: &Predicate<'_>) -> Option<(NodeIndex, TextRange)> {
    match predicate.node {
        PredicateNode::ReadAsType { bool_op, range, .. } => Some((bool_op, range)),
        _ => None,
    }
}

/// basedpython: which boolean operations the checker read as type expressions, as a reader of
/// reachability is told it ([`PredicateNode::ReadAsType`])
pub(crate) trait ReadsAsType<'db> {
    /// whether the operation `bool_op`, spanning `range`, is read as a type expression
    fn reads_as_type(&self, db: &'db dyn Db, bool_op: NodeIndex, range: TextRange) -> bool;

    /// whether the operation of every reading atom in `readings`, the ones the walk of
    /// `checkpoint` answered, is read as a value
    fn reads_each_as_value(
        &self,
        db: &'db dyn Db,
        _checkpoint: CheckpointKey<'db>,
        predicates: &IndexSlice<ScopedPredicateId, Predicate<'db>>,
        readings: &[ScopedPredicateId],
    ) -> bool {
        readings.iter().all(|&id| {
            reading_operation(&predicates[id])
                .is_none_or(|(bool_op, range)| !self.reads_as_type(db, bool_op, range))
        })
    }

    /// whether every operation is read as a value, so a formula can be narrowed as its
    /// [`NarrowingConstraints::value_reading`]. a reader that records its answers counts a yes
    /// as an answer for every operation it has yet to record
    fn reads_every_operation_as_value(&self, _db: &'db dyn Db) -> bool {
        false
    }
}

impl<'db, F: Fn(NodeIndex) -> bool> ReadsAsType<'db> for F {
    fn reads_as_type(&self, _db: &'db dyn Db, bool_op: NodeIndex, _range: TextRange) -> bool {
        self(bool_op)
    }
}

/// basedpython: how an inference starting from `root`, a node inside an operand of a boolean
/// operation, takes that operation, which the inference of the code around it reads
///
/// the inference's code runs only where its operand is evaluated. read as a value, the operation
/// gets to that operand only past its short-circuits, so where none gets there, as none gets to
/// the lambda in `1 or (lambda: x)()`, the code runs only if the operation is read as a type and
/// it is taken as one ([`operand_runs_only_as_type`]). otherwise it is taken as a value, as the
/// lambda in `(lambda: x) or (x := None)` sees no `x` the short-circuit skips
pub(crate) struct EnclosingReading<'db> {
    file: ProgramFile<'db>,
    root: TextRange,
    /// how each enclosing operation is taken, as a walk asks about one at every node it reads
    answers: RefCell<FxHashMap<NodeIndex, bool>>,
    /// whether any enclosing operation is read as a type
    reads_any_as_type: OnceCell<bool>,
}

impl<'db> EnclosingReading<'db> {
    pub(crate) fn new(file: ProgramFile<'db>, root: TextRange) -> Self {
        Self {
            file,
            root,
            answers: RefCell::default(),
            reads_any_as_type: OnceCell::new(),
        }
    }

    fn reads_any_as_type(&self, db: &'db dyn Db) -> bool {
        *self.reads_any_as_type.get_or_init(|| {
            let module = parsed_module(db, self.file.python_file(db)).load(db);
            covering_node(module.syntax().into(), self.root)
                .ancestors()
                .any(|node| {
                    node.as_expr_bool_op().is_some_and(|operation| {
                        self.reads_as_type(db, operation.node_index.load(), operation.range())
                            == Some(true)
                    })
                })
        })
    }

    /// whether `bool_op`, spanning `range`, is taken as a type expression, `None` when it does
    /// not enclose the root
    pub(crate) fn reads_as_type(
        &self,
        db: &'db dyn Db,
        bool_op: NodeIndex,
        range: TextRange,
    ) -> Option<bool> {
        if range == self.root || !range.contains_range(self.root) {
            return None;
        }
        if let Some(&answer) = self.answers.borrow().get(&bool_op) {
            return Some(answer);
        }
        let answer = operand_holding_runs_only_as_type(db, self.file, bool_op, self.root);
        self.answers.borrow_mut().insert(bool_op, answer);
        Some(answer)
    }
}

/// whether the operand of `bool_op` holding `range` is reached only where the operation is read
/// as a type
fn operand_holding_runs_only_as_type<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    bool_op: NodeIndex,
    range: TextRange,
) -> bool {
    let module = parsed_module(db, file.python_file(db)).load(db);
    let ast::AnyRootNodeRef::Expr(ast::Expr::BoolOp(operation)) = module.get_by_index(bool_op)
    else {
        return false;
    };
    operation
        .values
        .iter()
        .find(|operand| operand.range().contains_range(range))
        .is_some_and(|operand| operand_runs_only_as_type(db, file, bool_op, operand.range()))
}

/// basedpython: whether the operand spanning `operand` of the boolean operation `bool_op` is
/// reached only where the operation is read as a type: read as a value, the operation never
/// gets to it. the operations around it are taken as an inference inside them takes them
/// ([`EnclosingReading`]), every other as a value
#[salsa::tracked(returns(copy), cycle_initial=|_, _, _, _, _, _| false, heap_size=ruff_memory_usage::heap_size)]
fn operand_runs_only_as_type<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    bool_op: NodeIndex,
    operand: TextRange,
) -> bool {
    let module = parsed_module(db, file.python_file(db)).load(db);
    let ast::AnyRootNodeRef::Expr(operation) = module.get_by_index(bool_op) else {
        return false;
    };
    let index = semantic_index(db, file);
    let Some(scope) = index.try_expression_scope_id(&ast::ExprRef::from(operation)) else {
        return false;
    };
    let reading = OperandAsValue {
        file,
        bool_op,
        operand,
        answers: RefCell::default(),
    };
    !is_range_reachable_reading(db, index, scope, operand, &reading)
}

/// reads `bool_op` as a value, and each operation around `operand` as an inference inside it
/// takes it, so that only the short-circuits of those operations decide whether it is reached
struct OperandAsValue<'db> {
    file: ProgramFile<'db>,
    bool_op: NodeIndex,
    operand: TextRange,
    /// how each operation around `operand` is taken, see [`EnclosingReading`]
    answers: RefCell<FxHashMap<NodeIndex, bool>>,
}

impl<'db> ReadsAsType<'db> for OperandAsValue<'db> {
    fn reads_as_type(&self, db: &'db dyn Db, bool_op: NodeIndex, range: TextRange) -> bool {
        if bool_op == self.bool_op || range == self.operand || !range.contains_range(self.operand) {
            return false;
        }
        if let Some(&answer) = self.answers.borrow().get(&bool_op) {
            return answer;
        }
        let answer = operand_holding_runs_only_as_type(db, self.file, bool_op, self.operand);
        self.answers.borrow_mut().insert(bool_op, answer);
        answer
    }
}

/// Predicates from one use-def map. An inference region can share their outcomes between
/// reachability checks and narrowing projections that consult the same map.
#[derive(Clone, Copy)]
pub(crate) struct PredicateEvaluator<'a, 'db> {
    entries: &'a IndexSlice<ScopedPredicateId, Predicate<'db>>,
    cache: Option<&'a ReachabilityEvaluationCache<'db>>,
    required_outcomes: &'a [Option<bool>],
    /// basedpython: what the checker read as a type, where the reader was told it. without it,
    /// every boolean operation is read as a value
    reads_as_type: Option<&'a dyn ReadsAsType<'db>>,
}

impl<'a, 'db> PredicateEvaluator<'a, 'db> {
    fn uncached(
        entries: &'a IndexSlice<ScopedPredicateId, Predicate<'db>>,
        required_outcomes: &'a [Option<bool>],
    ) -> Self {
        Self {
            entries,
            cache: None,
            required_outcomes,
            reads_as_type: None,
        }
    }

    /// Reuse cached and required outcomes only for the graph that assigned the predicate IDs.
    ///
    /// basedpython: how the region reads its boolean operations is no property of a graph, so
    /// the cache answers it for every graph
    pub(crate) fn for_graph(
        entries: &'a IndexSlice<ScopedPredicateId, Predicate<'db>>,
        constraints: &ReachabilityConstraints,
        cache: Option<&'a ReachabilityEvaluationCache<'db>>,
    ) -> Self {
        let reads_as_type = cache.map(|cache| cache as &dyn ReadsAsType<'db>);
        let cache = cache
            .filter(|cache| cache.primary_constraints == std::ptr::from_ref(constraints).addr());
        Self {
            entries,
            cache,
            required_outcomes: cache.map_or(&[], |cache| cache.required_outcomes),
            reads_as_type,
        }
    }

    /// basedpython: this evaluator, reading the boolean operations as `reads_as_type` says
    fn reading(self, reads_as_type: Option<&'a dyn ReadsAsType<'db>>) -> Self {
        Self {
            reads_as_type,
            ..self
        }
    }

    fn mode(&self) -> ReachabilityMode {
        if self.required_outcomes.is_empty() {
            ReachabilityMode::Local
        } else {
            ReachabilityMode::Imported
        }
    }

    /// basedpython: whether `id` is an atom a reader supplies the truth of
    fn is_read_by_reader(&self, id: ScopedPredicateId) -> bool {
        matches!(self.entries[id].node, PredicateNode::ReadAsType { .. })
    }

    /// basedpython: whether this reads as a value the operation of every reading atom in
    /// `readings`, the ones the walk of `checkpoint` answered, as an evaluation without a reader
    /// does
    fn reads_each_as_value(
        &self,
        db: &'db dyn Db,
        checkpoint: CheckpointKey<'db>,
        readings: &[ScopedPredicateId],
    ) -> bool {
        self.reads_as_type.is_none_or(|reads_as_type| {
            reads_as_type.reads_each_as_value(db, checkpoint, self.entries, readings)
        })
    }

    /// basedpython: see [`ReadsAsType::reads_every_operation_as_value`]
    fn reads_every_operation_as_value(&self, db: &'db dyn Db) -> bool {
        self.reads_as_type
            .is_none_or(|reads_as_type| reads_as_type.reads_every_operation_as_value(db))
    }

    fn evaluate(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        id: ScopedPredicateId,
    ) -> Truthiness {
        let predicate = &self.entries[id];
        // what the reader was told can grow while the region is inferred, so it is never cached
        if let PredicateNode::ReadAsType { bool_op, range, .. } = predicate.node
            && let Some(reads_as_type) = self.reads_as_type
        {
            return Truthiness::from(reads_as_type.reads_as_type(db, bool_op, range))
                .negate_if(!predicate.is_positive);
        }
        // a reading atom is no runtime outcome, so a successful import assumes nothing of it
        if !self.is_read_by_reader(id)
            && let Some(&Some(outcome)) = self.required_outcomes.get(id.index())
        {
            return Truthiness::from(outcome);
        }
        let evaluate = || analyze_single(db, env, predicate);
        self.cache.map_or_else(evaluate, |cache| {
            cache
                .primary_predicates
                .get_or_evaluate(id.index(), evaluate)
        })
    }
}

/// Walk a segment of a reachability decision diagram.
///
/// An inhabited predicate selects its true, false, or ambiguous branch. An uninhabited predicate
/// cannot select either boolean branch, so only paths that bypass it remain reachable. Such paths
/// occur in both its true and false branches: evaluate both and take the conjunction of their
/// reachability. A stack holds pending branches, and a set avoids evaluating shared suffixes twice.
/// Stop as soon as any required branch is unreachable.
fn evaluate_reachability_path<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
    constraints: &ReachabilityConstraints,
    predicates: PredicateEvaluator<'_, 'db>,
    mut id: ScopedReachabilityConstraintId,
    mask: u32,
    mut readings: Option<&mut Vec<ScopedPredicateId>>,
) -> ReachabilitySegment {
    let env = ProgramEnvironment::from_scope(scope);
    let mut boundary = CheckpointBoundary::default();
    let mut pending = SmallVec::<[(_, _); 2]>::new();
    let mut seen: Option<FxHashSet<ScopedReachabilityConstraintId>> = None;
    let mut result = Truthiness::AlwaysTrue;

    loop {
        let reachability = if seen.as_mut().is_some_and(|seen| !seen.insert(id)) {
            // Every visited suffix already contributes to the conjunction.
            Truthiness::AlwaysTrue
        } else if let Some(reachability) = terminal_reachability(id) {
            reachability
        } else {
            let node = constraints.get_interior_node(id);
            // a reading atom is ordered by where its operation ends, not by its id, so only the
            // other atoms, whose ids decrease along every path, place a boundary
            if !predicates.is_read_by_reader(node.atom()) && boundary.crossed(node.atom(), mask) {
                // Widen the alignment eightfold at each checkpoint to keep the number of
                // lookups logarithmic. After ten shifts the mask is zero and the walk finishes
                // locally. This also bounds nested queries while combining uninhabited branches.
                let next = ReachabilitySegment::Continue {
                    id,
                    mask: mask << CHECKPOINT_MASK_SHIFT,
                };
                if pending.is_empty() && result.is_always_true() {
                    return next;
                }
                next.resolve(db, scope, constraints, predicates, readings.as_deref_mut())
            } else {
                if let Some(readings) = readings.as_deref_mut()
                    && predicates.is_read_by_reader(node.atom())
                {
                    readings.push(node.atom());
                }
                id = match predicates.evaluate(db, &env, node.atom()) {
                    Truthiness::AlwaysTrue => node.if_true(),
                    Truthiness::Ambiguous => node.if_ambiguous(),
                    Truthiness::AlwaysFalse => node.if_false(),
                    Truthiness::Uninhabited => {
                        // An uninhabited condition cannot take either branch. Retain only paths
                        // that bypass the condition, which are represented in both branches.
                        pending.push((node.if_false(), boundary));
                        seen.get_or_insert_with(FxHashSet::default);
                        node.if_true()
                    }
                };
                continue;
            }
        };

        result = result.and(reachability);
        if result.is_always_false() {
            return ReachabilitySegment::Complete(result);
        }
        let Some(next) = pending.pop() else {
            return ReachabilitySegment::Complete(result);
        };
        (id, boundary) = next;
    }
}

/// Caches a segment of a reachability decision diagram.
///
/// Returning a continuation keeps consecutive segments of a linear path independent during
/// both cold evaluation and Salsa validation after an edit.
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _, _, _, _| CheckpointSegment {
        segment: ReachabilitySegment::Complete(Truthiness::Ambiguous),
        readings: Box::default(),
    },
    heap_size = get_size2::GetSize::get_heap_size
)]
fn evaluate_reachability_checkpoint<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
    id: ScopedReachabilityConstraintId,
    mask: u32,
    mode: ReachabilityMode,
) -> CheckpointSegment {
    let use_def = use_def_map(db, scope);
    let predicates =
        PredicateEvaluator::uncached(use_def.predicates(), mode.assumptions(db, scope));
    let mut readings = Vec::new();
    let segment = evaluate_reachability_path(
        db,
        scope,
        use_def.reachability_constraints(),
        predicates,
        id,
        mask,
        Some(&mut readings),
    );
    readings.sort_unstable();
    readings.dedup();
    CheckpointSegment {
        segment,
        readings: readings.into_boxed_slice(),
    }
}

pub(crate) trait ReachabilityConstraintsExtension<'db> {
    /// Analyze the statically known reachability for a given constraint.
    fn evaluate(
        &self,
        db: &'db dyn Db,
        predicates: &IndexSlice<ScopedPredicateId, Predicate<'db>>,
        id: ScopedReachabilityConstraintId,
    ) -> Truthiness;
}

impl<'db> ReachabilityConstraintsExtension<'db> for ReachabilityConstraints {
    /// Analyze the statically known reachability for a given constraint.
    fn evaluate(
        &self,
        db: &'db dyn Db,
        predicates: &IndexSlice<ScopedPredicateId, Predicate<'db>>,
        id: ScopedReachabilityConstraintId,
    ) -> Truthiness {
        evaluate_reachability_constraint(db, self, predicates, id, None)
    }
}

pub(crate) fn narrow_type_by_constraint<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    evaluator: &NarrowingEvaluator<'_, 'db>,
    base_ty: Type<'db>,
    place: ScopedPlaceId,
) -> Type<'db> {
    let id = evaluator.constraint();
    match id {
        ScopedNarrowingConstraint::ALWAYS_TRUE => return base_ty,
        ScopedNarrowingConstraint::ALWAYS_FALSE => return Type::Never,
        _ => {}
    }

    NarrowingProjector::new(
        db,
        env,
        evaluator.narrowing_constraints(),
        PredicateEvaluator::uncached(evaluator.predicates(), &[]),
        evaluator.predicate_narrowing_targets(),
        place,
        base_ty,
    )
    .narrow(id, base_ty, ProjectionSharing::Isolated)
}

fn apply_accumulated_narrowing<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    base_ty: Type<'db>,
    accumulated: Option<NarrowingConstraint<'db>>,
) -> Type<'db> {
    match accumulated {
        Some(constraint) => NarrowingConstraint::intersection(base_ty)
            .merge_constraint_and(constraint)
            .evaluate_constraint_type(db, env),
        None => base_ty,
    }
}

/// Identifier for a node in a projected narrowing graph.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct ProjectedNarrowingNodeId(usize);

impl ProjectedNarrowingNodeId {
    /// Terminal node for paths that remain reachable.
    const ALWAYS_TRUE: Self = Self(usize::MAX);
    /// Terminal node for paths that are statically unreachable.
    const ALWAYS_FALSE: Self = Self(usize::MAX - 1);

    fn is_terminal(self) -> bool {
        self == Self::ALWAYS_TRUE || self == Self::ALWAYS_FALSE
    }
}

/// Interior node in a projected narrowing graph.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct ProjectedNarrowingNode {
    atom: ScopedPredicateId,
    if_true: ProjectedNarrowingNodeId,
    if_uncertain: ProjectedNarrowingNodeId,
    if_false: ProjectedNarrowingNodeId,
}

/// A projected predicate or a suffix whose projection can be deferred until it is needed.
#[derive(Clone, Copy, Debug)]
enum ProjectedNarrowingEntry<'db> {
    Predicate(ProjectedNarrowingNode),
    /// A nonterminal suffix. Constant suffixes use the graph's existing terminal IDs instead.
    Checkpoint {
        constraint: ScopedNarrowingConstraint,
        ty: Type<'db>,
    },
}

/// Narrowing graph containing only predicates that can narrow one place.
#[derive(Default)]
struct ProjectedNarrowingGraph<'db> {
    nodes: Vec<ProjectedNarrowingEntry<'db>>,
    referenced: Vec<bool>,
    joins: Vec<bool>,
    node_cache: FxHashMap<ProjectedNarrowingNode, ProjectedNarrowingNodeId>,
    or_cache:
        FxHashMap<(ProjectedNarrowingNodeId, ProjectedNarrowingNodeId), ProjectedNarrowingNodeId>,
    predicate_constraints_cache: FxHashMap<
        ScopedPredicateId,
        (
            Option<NarrowingConstraint<'db>>,
            Option<NarrowingConstraint<'db>>,
        ),
    >,
}

impl<'db> ProjectedNarrowingGraph<'db> {
    /// Returns an interior projected node by ID.
    fn node(&self, id: ProjectedNarrowingNodeId) -> ProjectedNarrowingEntry<'db> {
        self.nodes[id.0]
    }

    /// Marks a projected node as shared once multiple paths or binding roots reach it.
    fn record_reference(&mut self, id: ProjectedNarrowingNodeId) {
        if !id.is_terminal() && std::mem::replace(&mut self.referenced[id.0], true) {
            self.joins[id.0] = true;
        }
    }
}

/// A cached type together with the terminal shape of its canonical projected graph.
///
/// Joins need to recognize an unconstrained suffix before applying `TypeGuard` replacement.
/// Similarly, an unreachable graph must be eliminated before a later predicate can replace `Never`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
enum ProjectedNarrowingCheckpoint<'db> {
    Unreachable,
    Unconstrained,
    Narrowed {
        ty: Type<'db>,
        /// The constraint before this guard, if it projected to `ALWAYS_TRUE` for this place.
        prefix: Option<ScopedNarrowingConstraint>,
    },
}

impl<'db> ProjectedNarrowingCheckpoint<'db> {
    fn ty(self, base_ty: Type<'db>) -> Type<'db> {
        match self {
            Self::Unreachable => Type::Never,
            Self::Unconstrained => base_ty,
            Self::Narrowed { ty, .. } => ty,
        }
    }
}

/// Evaluates a stable suffix with the canonical projected-graph evaluator.
///
/// The root is projected directly to avoid querying its own checkpoint. Descendant checkpoints
/// contribute their cached types and terminal shape. Nonterminal suffixes are expanded locally only
/// when simplifying a join requires their predicates.
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, id, _, _, _, _, _, _| NarrowingCheckpoint {
        projection: ProjectedNarrowingCheckpoint::Narrowed {
            ty: Type::divergent(id),
            prefix: None,
        },
        readings: Box::default(),
    },
    cycle_fn = |db: &'db dyn Db, cycle, previous: &NarrowingCheckpoint<'db>, result: NarrowingCheckpoint<'db>, scope: ScopeId<'db>, _, _, base_ty, _| {
        match result.projection {
            ProjectedNarrowingCheckpoint::Narrowed { ty, .. } => NarrowingCheckpoint {
                projection: ProjectedNarrowingCheckpoint::Narrowed {
                    ty: ty.cycle_normalized(
                        db,
                        &ProgramEnvironment::from_scope(scope),
                        previous.projection.ty(base_ty),
                        cycle,
                    ),
                    prefix: None,
                },
                readings: result.readings,
            },
            _ => result,
        }
    },
    heap_size = get_size2::GetSize::get_heap_size
)]
fn evaluate_projected_narrowing_checkpoint<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
    place: ScopedPlaceId,
    constraint: ScopedNarrowingConstraint,
    base_ty: Type<'db>,
    mode: ReachabilityMode,
) -> NarrowingCheckpoint<'db> {
    let env = ProgramEnvironment::from_scope(scope);
    let use_def = use_def_map(db, scope);
    let evaluator = use_def.narrowing_evaluator(constraint);
    let mut projector = NarrowingProjector::new(
        db,
        &env,
        evaluator.narrowing_constraints(),
        PredicateEvaluator::uncached(use_def.predicates(), mode.assumptions(db, scope)),
        evaluator.predicate_narrowing_targets(),
        place,
        base_ty,
    );
    let root = projector.project(constraint, ProjectionRoot::Checkpoint);
    let projection = match root {
        ProjectedNarrowingNodeId::ALWAYS_FALSE => ProjectedNarrowingCheckpoint::Unreachable,
        ProjectedNarrowingNodeId::ALWAYS_TRUE => ProjectedNarrowingCheckpoint::Unconstrained,
        _ => ProjectedNarrowingCheckpoint::Narrowed {
            prefix: guarded_prefix(projector.constraints.get_interior_node(constraint)).filter(
                |prefix| {
                    projector.project_cache.get(prefix)
                        == Some(&ProjectedNarrowingNodeId::ALWAYS_TRUE)
                },
            ),
            ty: projector.narrow_projected(root, base_ty),
        },
    };
    let mut readings = projector.readings;
    readings.sort_unstable();
    readings.dedup();
    NarrowingCheckpoint {
        projection,
        readings: readings.into_boxed_slice(),
    }
}

/// basedpython: a narrowed suffix, and the reading atoms its projection answered, each reading
/// its operation as a value
#[derive(Clone, Debug, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
struct NarrowingCheckpoint<'db> {
    projection: ProjectedNarrowingCheckpoint<'db>,
    readings: Box<[ScopedPredicateId]>,
}

type ProjectionCache = FxHashMap<ScopedNarrowingConstraint, ProjectedNarrowingNodeId>;

/// Returns the earlier constraint in `guard && prefix` or `!guard && prefix`.
fn guarded_prefix(node: &NarrowingNode) -> Option<ScopedNarrowingConstraint> {
    const FALSE: ScopedNarrowingConstraint = ScopedNarrowingConstraint::ALWAYS_FALSE;
    match (node.if_true, node.if_uncertain, node.if_false) {
        (prefix, FALSE, FALSE) | (FALSE, FALSE, prefix) if !prefix.is_terminal() => Some(prefix),
        _ => None,
    }
}

/// Whether another binding can reuse the same [`NarrowingProjector`].
#[derive(Clone, Copy)]
pub(crate) enum ProjectionSharing {
    /// The projector narrows a single constraint in a fresh graph.
    Isolated,
    /// Several bindings may reuse the predicates expanded in this graph.
    Shared,
}

/// Why the projector is visiting the root of a constraint.
#[derive(Clone, Copy)]
enum ProjectionRoot {
    /// Narrow a type, using the root's checkpoint if available.
    Binding(ProjectionSharing),
    /// Compute a checkpoint in a fresh graph. Project the root directly to avoid querying itself.
    Checkpoint,
    /// Expand a checkpoint in the current graph so a join can combine its predicates
    /// with those of the other branch.
    Expansion,
}

/// Narrows bindings of one place while reusing their shared constraint suffixes.
pub(crate) struct NarrowingProjector<'a, 'db> {
    db: &'db dyn Db,
    env: &'a ProgramEnvironment<'db>,
    constraints: &'a NarrowingConstraints,
    predicates: PredicateEvaluator<'a, 'db>,
    narrowing_predicates: &'a [(ScopedPredicateId, ScopedPlaceId)],
    place: ScopedPlaceId,
    base_ty: Type<'db>,
    /// Checkpoint entries retain narrowed types, so projections are specific to the binding type.
    project_cache: ProjectionCache,
    other_projections: FxHashMap<Type<'db>, ProjectionCache>,
    graph: ProjectedNarrowingGraph<'db>,
    narrowed_cache: FxHashMap<(ProjectedNarrowingNodeId, Type<'db>), Type<'db>>,
    /// basedpython: the reading atoms the projection answered, see [`NarrowingCheckpoint`]
    readings: Vec<ScopedPredicateId>,
}

impl<'a, 'db> NarrowingProjector<'a, 'db> {
    /// Creates a projector for narrowing `place`.
    pub(crate) fn new(
        db: &'db dyn Db,
        env: &'a ProgramEnvironment<'db>,
        constraints: &'a NarrowingConstraints,
        predicates: PredicateEvaluator<'a, 'db>,
        predicate_narrowing_targets: &'a PredicateNarrowingTargets,
        place: ScopedPlaceId,
        base_ty: Type<'db>,
    ) -> Self {
        Self {
            db,
            env,
            constraints,
            predicates,
            narrowing_predicates: predicate_narrowing_targets.for_place(place),
            place,
            base_ty,
            project_cache: ProjectionCache::default(),
            other_projections: FxHashMap::default(),
            graph: ProjectedNarrowingGraph::default(),
            narrowed_cache: FxHashMap::default(),
            readings: Vec::new(),
        }
    }

    /// Narrows a binding while reusing projections and shared suffixes from earlier bindings.
    pub(crate) fn narrow(
        &mut self,
        constraint: ScopedNarrowingConstraint,
        base_ty: Type<'db>,
        sharing: ProjectionSharing,
    ) -> Type<'db> {
        match constraint {
            ScopedNarrowingConstraint::ALWAYS_TRUE => return base_ty,
            ScopedNarrowingConstraint::ALWAYS_FALSE => return Type::Never,
            _ => {}
        }

        // Reachability gates can mention predicates that do not narrow this place.
        // Avoid evaluating unrelated expressions, which can introduce inference cycles.
        if self.narrowing_predicates.is_empty() {
            return base_ty;
        }

        let constraint = match self.constraints.value_reading(constraint) {
            Some(value_reading) if self.predicates.reads_every_operation_as_value(self.db) => {
                value_reading
            }
            _ => constraint,
        };
        match constraint {
            ScopedNarrowingConstraint::ALWAYS_TRUE => return base_ty,
            ScopedNarrowingConstraint::ALWAYS_FALSE => return Type::Never,
            _ => {}
        }

        // Keep the current type out of the key for every visited node. Only places with
        // bindings of different types need more than one projection table.
        if self.base_ty != base_ty {
            let next = self.other_projections.remove(&base_ty).unwrap_or_default();
            let previous = std::mem::replace(&mut self.project_cache, next);
            self.other_projections.insert(self.base_ty, previous);
            self.base_ty = base_ty;
        }

        let root = self.project(constraint, ProjectionRoot::Binding(sharing));
        self.narrow_projected(root, base_ty)
    }

    /// Narrows a projected constraint while reusing suffix results for its original binding type.
    ///
    /// Registering each root lets the graph recognize shared joins incrementally.
    fn narrow_projected(
        &mut self,
        root: ProjectedNarrowingNodeId,
        base_ty: Type<'db>,
    ) -> Type<'db> {
        if root == ProjectedNarrowingNodeId::ALWAYS_TRUE {
            return base_ty;
        }
        if root == ProjectedNarrowingNodeId::ALWAYS_FALSE {
            return Type::Never;
        }
        self.graph.record_reference(root);

        let key = (root, base_ty);
        if let Some(cached) = self.narrowed_cache.get(&key) {
            return *cached;
        }

        let mut context = ProjectedNarrowingContext {
            db: self.db,
            env: self.env,
            base_ty,
            graph: &self.graph,
            join_cache: &mut self.narrowed_cache,
        };
        let narrowed = context.narrow(root, None);
        self.narrowed_cache.insert(key, narrowed);
        narrowed
    }

    /// Returns whether the predicate can narrow the place being projected.
    fn can_narrow(&self, predicate: ScopedPredicateId) -> bool {
        self.narrowing_predicates
            .binary_search_by_key(&predicate, |&(id, _)| id)
            .is_ok()
    }

    /// Returns the cached positive and negative narrowing constraints for a predicate.
    fn predicate_constraints(
        &mut self,
        predicate_id: ScopedPredicateId,
    ) -> (
        Option<NarrowingConstraint<'db>>,
        Option<NarrowingConstraint<'db>>,
    ) {
        if !self.can_narrow(predicate_id) {
            return (None, None);
        }

        let env = self.env;
        let db = self.db;
        if let Some(cached) = self.graph.predicate_constraints_cache.get(&predicate_id) {
            return cached.clone();
        }

        let constraints =
            infer_narrowing_constraints(db, env, self.predicates.entries[predicate_id], self.place);
        self.graph
            .predicate_constraints_cache
            .insert(predicate_id, constraints.clone());
        constraints
    }

    /// Interns a projected node, collapsing nodes with identical branches.
    fn add_node(&mut self, node: ProjectedNarrowingNode) -> ProjectedNarrowingNodeId {
        if node.if_uncertain == ProjectedNarrowingNodeId::ALWAYS_TRUE {
            return ProjectedNarrowingNodeId::ALWAYS_TRUE;
        }
        if node.if_true == node.if_false && node.if_true == node.if_uncertain {
            return node.if_true;
        }

        // Find and absorb cofactors if we can. (See `ty_python_core::narrowing_constraints` for
        // more details.)
        // `if_uncertain` contributes to both cofactors. If either cofactor is already true,
        // then the remaining cofactor can be lifted into `if_uncertain`, avoiding shapes like
        // `A or (not A and B)`.
        let when_true = self.or(node.if_true, node.if_uncertain);
        let when_false = self.or(node.if_false, node.if_uncertain);
        if when_true == when_false {
            return when_true;
        }
        if when_true == ProjectedNarrowingNodeId::ALWAYS_TRUE
            && !(node.if_true == ProjectedNarrowingNodeId::ALWAYS_TRUE
                && node.if_false == ProjectedNarrowingNodeId::ALWAYS_FALSE)
        {
            return self.add_node(ProjectedNarrowingNode {
                atom: node.atom,
                if_true: ProjectedNarrowingNodeId::ALWAYS_TRUE,
                if_uncertain: when_false,
                if_false: ProjectedNarrowingNodeId::ALWAYS_FALSE,
            });
        }
        if when_false == ProjectedNarrowingNodeId::ALWAYS_TRUE
            && !(node.if_true == ProjectedNarrowingNodeId::ALWAYS_FALSE
                && node.if_false == ProjectedNarrowingNodeId::ALWAYS_TRUE)
        {
            return self.add_node(ProjectedNarrowingNode {
                atom: node.atom,
                if_true: ProjectedNarrowingNodeId::ALWAYS_FALSE,
                if_uncertain: when_true,
                if_false: ProjectedNarrowingNodeId::ALWAYS_TRUE,
            });
        }

        if let Some(cached) = self.graph.node_cache.get(&node) {
            return *cached;
        }

        let id = ProjectedNarrowingNodeId(self.graph.nodes.len());
        self.graph
            .nodes
            .push(ProjectedNarrowingEntry::Predicate(node));
        self.graph.referenced.push(false);
        self.graph.joins.push(false);
        self.graph.node_cache.insert(node, id);

        for next in [node.if_true, node.if_uncertain, node.if_false] {
            self.graph.record_reference(next);
        }

        id
    }

    /// Combines two paths without copying one path into both outcomes of the other's predicate.
    fn or(
        &mut self,
        left: ProjectedNarrowingNodeId,
        right: ProjectedNarrowingNodeId,
    ) -> ProjectedNarrowingNodeId {
        if left == right || left == ProjectedNarrowingNodeId::ALWAYS_TRUE {
            return left;
        }
        if right == ProjectedNarrowingNodeId::ALWAYS_TRUE {
            return right;
        }
        if left == ProjectedNarrowingNodeId::ALWAYS_FALSE {
            return right;
        }
        if right == ProjectedNarrowingNodeId::ALWAYS_FALSE {
            return left;
        }

        let key = if left.0 <= right.0 {
            (left, right)
        } else {
            (right, left)
        };
        if let Some(cached) = self.graph.or_cache.get(&key) {
            return *cached;
        }

        let (left_node, right_node) = match (self.graph.node(left), self.graph.node(right)) {
            (ProjectedNarrowingEntry::Checkpoint { constraint, .. }, _) => {
                let expanded = self.expand_checkpoint(left, constraint);
                return self.or(expanded, right);
            }
            (_, ProjectedNarrowingEntry::Checkpoint { constraint, .. }) => {
                let expanded = self.expand_checkpoint(right, constraint);
                return self.or(left, expanded);
            }
            (
                ProjectedNarrowingEntry::Predicate(left),
                ProjectedNarrowingEntry::Predicate(right),
            ) => (left, right),
        };
        let result = match left_node.atom.cmp(&right_node.atom).reverse() {
            std::cmp::Ordering::Equal => {
                let if_true = self.or(left_node.if_true, right_node.if_true);
                let if_uncertain = self.or(left_node.if_uncertain, right_node.if_uncertain);
                let if_false = self.or(left_node.if_false, right_node.if_false);
                self.add_node(ProjectedNarrowingNode {
                    atom: left_node.atom,
                    if_true,
                    if_uncertain,
                    if_false,
                })
            }
            std::cmp::Ordering::Less => {
                let if_uncertain = self.or(left_node.if_uncertain, right);
                self.add_node(ProjectedNarrowingNode {
                    atom: left_node.atom,
                    if_true: left_node.if_true,
                    if_uncertain,
                    if_false: left_node.if_false,
                })
            }
            std::cmp::Ordering::Greater => {
                let if_uncertain = self.or(left, right_node.if_uncertain);
                self.add_node(ProjectedNarrowingNode {
                    atom: right_node.atom,
                    if_true: right_node.if_true,
                    if_uncertain,
                    if_false: right_node.if_false,
                })
            }
        };

        self.graph.or_cache.insert(key, result);
        result
    }

    /// Expands a deferred suffix when canonicalizing a join requires its predicates.
    ///
    /// Keeping checkpoints opaque during evaluation avoids repeated work. During projection,
    /// however, inspecting their predicates lets complementary branches cancel before `TypeGuard`
    /// replacement or ordinary narrowing is applied.
    fn expand_checkpoint(
        &mut self,
        id: ProjectedNarrowingNodeId,
        constraint: ScopedNarrowingConstraint,
    ) -> ProjectedNarrowingNodeId {
        if let Some(cached) = self.project_cache.get(&constraint).copied()
            && cached != id
        {
            return cached;
        }
        self.project_cache.remove(&constraint);
        self.project(constraint, ProjectionRoot::Expansion)
    }

    /// Finds the preceding constraint for a guard or a guarded call. For
    /// `if guard: call()`, the taken path requires `guard && prefix` and
    /// the bypass requires `!guard && prefix`. Both lead back to `prefix`.
    fn common_prefix(&self, node: &NarrowingNode) -> Option<ScopedNarrowingConstraint> {
        if let Some(prefix) = guarded_prefix(node) {
            return Some(prefix);
        }
        if !matches!(
            self.predicates.entries[node.atom].node,
            PredicateNode::IsNonTerminalCall(_)
        ) || node.if_false != ScopedNarrowingConstraint::ALWAYS_FALSE
            || node.if_true.is_terminal()
            || node.if_uncertain.is_terminal()
        {
            return None;
        }
        let taken = self.constraints.get_interior_node(node.if_true);
        let bypass = self.constraints.get_interior_node(node.if_uncertain);
        let prefix = guarded_prefix(taken)?;
        (taken.atom == bypass.atom
            && guarded_prefix(bypass) == Some(prefix)
            && self.can_narrow(taken.atom))
        .then_some(prefix)
    }

    /// Projects one constraint node into the graph for this place.
    fn project(
        &mut self,
        root: ScopedNarrowingConstraint,
        origin: ProjectionRoot,
    ) -> ProjectedNarrowingNodeId {
        type Id = ScopedNarrowingConstraint;
        enum Action<'a> {
            Visit(Id),
            VisitBranches(Id, &'a NarrowingNode),
            FinishNonTerminal { id: Id, branch: Id, bypass: Id },
            FinishPredicate(Id, &'a NarrowingNode),
        }
        let db = self.db;

        // Expanding a checkpoint also expands some of its descendants. Another
        // branch (e.g. an exception handler) or binding may reuse those expanded
        // predicates when narrowing. Skip a prefix only when every path to its
        // descendants from this projector's sole root passes through the prefix.
        let mut common_prefix = matches!(
            origin,
            ProjectionRoot::Binding(ProjectionSharing::Isolated) | ProjectionRoot::Checkpoint
        )
        .then_some(root);
        let mut actions = SmallVec::<[Action; 8]>::new();
        actions.push(Action::Visit(root));

        while let Some(action) = actions.pop() {
            match action {
                Action::Visit(id) => {
                    if id.is_terminal() || self.project_cache.contains_key(&id) {
                        continue;
                    }

                    let node = self.constraints.get_interior_node(id);
                    if common_prefix == Some(id) {
                        common_prefix = self.common_prefix(node);
                    }
                    let predicate = self.predicates.entries[node.atom];
                    let index = node.atom.index();
                    let checkpoint_position =
                        index ^ (index / NARROWING_EVALUATION_CHECKPOINT_INTERVAL);
                    if (id != root || matches!(origin, ProjectionRoot::Binding(_)))
                        && !creation::is_statement_reading(db, self.env)
                        && (checkpoint_position + 1)
                            .is_multiple_of(NARROWING_EVALUATION_CHECKPOINT_INTERVAL)
                        && (self.can_narrow(node.atom)
                            || matches!(
                                predicate.node,
                                PredicateNode::ContextManagerSuppresses { .. }
                            ))
                    {
                        let scope = predicate_scope(db, &predicate);
                        let mode = self.predicates.mode();
                        let checkpoint = evaluate_projected_narrowing_checkpoint(
                            db,
                            scope,
                            self.place,
                            id,
                            self.base_ty,
                            mode,
                        );
                        let key = CheckpointKey::Narrowing {
                            scope,
                            place: self.place,
                            constraint: id,
                            base_ty: self.base_ty,
                            mode,
                        };
                        // the checkpoint read each operation as a value, so where this reads
                        // one of them as a type the suffix is projected here
                        if self
                            .predicates
                            .reads_each_as_value(db, key, &checkpoint.readings)
                        {
                            self.readings.extend_from_slice(&checkpoint.readings);
                            let projected = match checkpoint.projection {
                                ProjectedNarrowingCheckpoint::Unreachable => {
                                    ProjectedNarrowingNodeId::ALWAYS_FALSE
                                }
                                ProjectedNarrowingCheckpoint::Unconstrained => {
                                    ProjectedNarrowingNodeId::ALWAYS_TRUE
                                }
                                ProjectedNarrowingCheckpoint::Narrowed { ty, prefix } => {
                                    if let Some(prefix) = prefix
                                        && common_prefix == Some(prefix)
                                    {
                                        // Let the ordinary expansion combine both arms of
                                        // the guard without revisiting the earlier calls.
                                        self.project_cache
                                            .insert(prefix, ProjectedNarrowingNodeId::ALWAYS_TRUE);
                                    }
                                    let projected =
                                        ProjectedNarrowingNodeId(self.graph.nodes.len());
                                    self.graph.nodes.push(ProjectedNarrowingEntry::Checkpoint {
                                        constraint: id,
                                        ty,
                                    });
                                    self.graph.referenced.push(false);
                                    self.graph.joins.push(false);
                                    projected
                                }
                            };
                            self.project_cache.insert(id, projected);
                            continue;
                        }
                    }
                    actions.push(Action::VisitBranches(id, node));
                    actions.push(Action::Visit(node.if_uncertain));
                }
                Action::VisitBranches(id, node) => {
                    // This path bypasses the predicate. If it admits every value, the
                    // conditional paths cannot narrow this place.
                    if self.projected_node(node.if_uncertain)
                        == ProjectedNarrowingNodeId::ALWAYS_TRUE
                    {
                        self.project_cache
                            .insert(id, ProjectedNarrowingNodeId::ALWAYS_TRUE);
                        continue;
                    }
                    let predicate = self.predicates.entries[node.atom];
                    if !matches!(
                        predicate.node,
                        PredicateNode::IsNonTerminalCall(_)
                            | PredicateNode::ContextManagerSuppresses { .. }
                            | PredicateNode::ReadAsType { .. }
                    ) {
                        actions.push(Action::FinishPredicate(id, node));
                        actions.push(Action::Visit(node.if_false));
                        actions.push(Action::Visit(node.if_true));
                        continue;
                    }
                    if self.predicates.is_read_by_reader(node.atom) {
                        self.readings.push(node.atom);
                    }
                    let branch = match self.predicates.evaluate(self.db, self.env, node.atom) {
                        Truthiness::AlwaysTrue => node.if_true,
                        Truthiness::AlwaysFalse => node.if_false,
                        Truthiness::Uninhabited => ScopedNarrowingConstraint::ALWAYS_FALSE,
                        Truthiness::Ambiguous => {
                            unreachable!(
                                "statically decidable predicates should never be Ambiguous"
                            )
                        }
                    };

                    actions.push(Action::FinishNonTerminal {
                        id,
                        branch,
                        bypass: node.if_uncertain,
                    });
                    actions.push(Action::Visit(branch));
                }
                Action::FinishNonTerminal { id, branch, bypass } => {
                    let branch = self.projected_node(branch);
                    let if_uncertain = self.projected_node(bypass);
                    let projected = self.or(branch, if_uncertain);
                    self.project_cache.insert(id, projected);
                }
                Action::FinishPredicate(id, node) => {
                    let if_true = self.projected_node(node.if_true);
                    let if_uncertain = self.projected_node(node.if_uncertain);
                    let if_false = self.projected_node(node.if_false);
                    // If the bypass already covers both conditional branches, their
                    // predicate cannot affect the projection.
                    if [if_true, if_false].into_iter().all(|branch| {
                        branch == ProjectedNarrowingNodeId::ALWAYS_FALSE || branch == if_uncertain
                    }) {
                        self.project_cache.insert(id, if_uncertain);
                        continue;
                    }
                    let (pos_constraint, neg_constraint) = self.predicate_constraints(node.atom);

                    let projected = if pos_constraint.is_none() && neg_constraint.is_none() {
                        // This node represents `if_uncertain || (P && if_true) || (!P && if_false)`.
                        // Since the predicate `P` cannot narrow this place, remove it while retaining only branches that `P` can take.
                        // Including a statically unreachable branch could erase narrowing from the reachable branch.
                        match self.predicates.evaluate(self.db, self.env, node.atom) {
                            Truthiness::AlwaysTrue => self.or(if_true, if_uncertain),
                            Truthiness::AlwaysFalse => self.or(if_false, if_uncertain),
                            Truthiness::Ambiguous => {
                                let either = self.or(if_true, if_false);
                                self.or(either, if_uncertain)
                            }
                            Truthiness::Uninhabited => if_uncertain,
                        }
                    } else {
                        self.add_node(ProjectedNarrowingNode {
                            atom: node.atom,
                            if_true,
                            if_uncertain,
                            if_false,
                        })
                    };
                    self.project_cache.insert(id, projected);
                }
            }
        }

        self.projected_node(root)
    }

    fn projected_node(&self, id: ScopedNarrowingConstraint) -> ProjectedNarrowingNodeId {
        match id {
            ScopedNarrowingConstraint::ALWAYS_TRUE => ProjectedNarrowingNodeId::ALWAYS_TRUE,
            ScopedNarrowingConstraint::ALWAYS_FALSE => ProjectedNarrowingNodeId::ALWAYS_FALSE,
            _ => self.project_cache[&id],
        }
    }
}

/// Evaluates narrowed types over a projected narrowing graph.
struct ProjectedNarrowingContext<'a, 'db> {
    db: &'db dyn Db,
    env: &'a ProgramEnvironment<'db>,
    base_ty: Type<'db>,
    graph: &'a ProjectedNarrowingGraph<'db>,
    /// Caches each shared suffix for the binding type being narrowed.
    join_cache: &'a mut FxHashMap<(ProjectedNarrowingNodeId, Type<'db>), Type<'db>>,
}

impl<'db> ProjectedNarrowingContext<'_, 'db> {
    fn is_join(&self, id: ProjectedNarrowingNodeId) -> bool {
        !id.is_terminal() && self.graph.joins[id.0]
    }

    /// Evaluates one projected join from its boundary and caches its narrowed suffix type.
    fn narrow_join(&mut self, id: ProjectedNarrowingNodeId) -> Type<'db> {
        let key = (id, self.base_ty);
        if let Some(cached) = self.join_cache.get(&key) {
            return *cached;
        }

        let result = self.narrow_uncached(id, None);
        self.join_cache.insert(key, result);
        result
    }

    /// Recursively evaluates a projected path while accumulating narrowing constraints.
    fn narrow(
        &mut self,
        id: ProjectedNarrowingNodeId,
        accumulated: Option<NarrowingConstraint<'db>>,
    ) -> Type<'db> {
        let db = self.db;
        if self.is_join(id) {
            // Preserve replacement narrowing order at a join: evaluate the shared suffix once,
            // then apply the constraints accumulated before the join to its narrowed type.
            let suffix_ty = self.narrow_join(id);
            return apply_accumulated_narrowing(db, self.env, suffix_ty, accumulated);
        }

        self.narrow_uncached(id, accumulated)
    }

    /// Recursively evaluates an unshared projected path while accumulating narrowing constraints.
    fn narrow_uncached(
        &mut self,
        id: ProjectedNarrowingNodeId,
        accumulated: Option<NarrowingConstraint<'db>>,
    ) -> Type<'db> {
        let db = self.db;
        if id == ProjectedNarrowingNodeId::ALWAYS_FALSE {
            return Type::Never;
        }

        if id == ProjectedNarrowingNodeId::ALWAYS_TRUE {
            apply_accumulated_narrowing(db, self.env, self.base_ty, accumulated)
        } else {
            let node = match self.graph.node(id) {
                ProjectedNarrowingEntry::Predicate(node) => node,
                ProjectedNarrowingEntry::Checkpoint { ty, .. } => {
                    return apply_accumulated_narrowing(db, self.env, ty, accumulated);
                }
            };
            let (pos_constraint, neg_constraint) =
                self.graph.predicate_constraints_cache[&node.atom].clone();

            if node.if_true == ProjectedNarrowingNodeId::ALWAYS_FALSE
                && node.if_uncertain == ProjectedNarrowingNodeId::ALWAYS_FALSE
            {
                let false_accumulated = accumulate_constraint(accumulated, neg_constraint);
                self.narrow(node.if_false, false_accumulated)
            } else if node.if_false == ProjectedNarrowingNodeId::ALWAYS_FALSE
                && node.if_uncertain == ProjectedNarrowingNodeId::ALWAYS_FALSE
            {
                let true_accumulated = accumulate_constraint(accumulated, pos_constraint);
                self.narrow(node.if_true, true_accumulated)
            } else {
                let true_accumulated = accumulate_constraint(accumulated.clone(), pos_constraint);
                let true_ty = self.narrow(node.if_true, true_accumulated);

                let uncertain_ty = self.narrow(node.if_uncertain, accumulated.clone());

                let false_accumulated = accumulate_constraint(accumulated, neg_constraint);
                let false_ty = self.narrow(node.if_false, false_accumulated);

                let true_or_uncertain =
                    UnionType::from_two_elements(db, self.env, true_ty, uncertain_ty);
                UnionType::from_two_elements(db, self.env, true_or_uncertain, false_ty)
            }
        }
    }
}

fn analyze_single_pattern_predicate_kind<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    predicate_kind: &PatternPredicateKind<'db>,
    subject_ty: Type<'db>,
    precomputed_definite_match_ty: Option<Type<'db>>,
) -> Truthiness {
    match predicate_kind {
        // basedpython: a resolved bare `case A:` tests for its member exactly as
        // `case Color.Red:` would; an unresolved one is a capture and matches
        PatternPredicateKind::CaseName(case_name) => {
            let Some(member_ty) = case_name_pattern_type(db, env, case_name) else {
                return Truthiness::AlwaysTrue;
            };
            if subject_ty.is_subtype_of(db, env, member_ty) {
                Truthiness::AlwaysTrue
            } else if subject_ty.is_disjoint_from(db, env, member_ty) {
                Truthiness::AlwaysFalse
            } else {
                Truthiness::Ambiguous
            }
        }
        PatternPredicateKind::Value(value) => {
            let value_ty =
                infer_same_file_expression_type_in(db, env, *value, TypeContext::default());

            equality_truthiness(
                db,
                env,
                subject_ty,
                value_ty,
                ComparisonSoundnessPolicy::from_analysis_settings(
                    db.analysis_settings(value.file(db)),
                ),
            )
        }
        PatternPredicateKind::Singleton(singleton) => {
            let singleton_ty = singleton_pattern_type(db, env, *singleton);

            if subject_ty.is_equivalent_to(db, env, singleton_ty) {
                Truthiness::AlwaysTrue
            } else if subject_ty.is_disjoint_from(db, env, singleton_ty) {
                Truthiness::AlwaysFalse
            } else {
                Truthiness::Ambiguous
            }
        }
        PatternPredicateKind::Or(predicates)
            if let Some(matched) = same_enum_or_pattern_type(db, env, predicates, subject_ty) =>
        {
            if subject_ty.is_disjoint_from(db, env, matched) {
                Truthiness::AlwaysFalse
            } else if IntersectionType::from_positive_and_negative(db, env, subject_ty, matched)
                .is_never()
            {
                Truthiness::AlwaysTrue
            } else {
                Truthiness::Ambiguous
            }
        }
        PatternPredicateKind::Or(predicates) => {
            use std::ops::ControlFlow;

            let mut remaining_subject_ty = subject_ty;
            let (ControlFlow::Break(truthiness) | ControlFlow::Continue(truthiness)) = predicates
                .iter()
                .map(|p| {
                    let narrowed_subject_ty = remaining_subject_ty;

                    let definitely_matched =
                        definite_match_pattern_type_for_subject(db, env, p, narrowed_subject_ty);

                    let truthiness =
                        if narrowed_subject_ty.is_subtype_of(db, env, definitely_matched) {
                            Truthiness::AlwaysTrue
                        } else {
                            analyze_single_pattern_predicate_kind(
                                db,
                                env,
                                p,
                                narrowed_subject_ty,
                                Some(definitely_matched),
                            )
                        };

                    remaining_subject_ty =
                        pattern_binding_fallthrough_type(db, env, p, narrowed_subject_ty);
                    truthiness
                })
                // this is just a "max", but with a slight optimization:
                // `AlwaysTrue` is the "greatest" possible element, so we short-circuit if we get there
                .try_fold(Truthiness::AlwaysFalse, |acc, next| match (acc, next) {
                    (Truthiness::AlwaysTrue, _) | (_, Truthiness::AlwaysTrue) => {
                        ControlFlow::Break(Truthiness::AlwaysTrue)
                    }
                    (Truthiness::Ambiguous, _) | (_, Truthiness::Ambiguous) => {
                        ControlFlow::Continue(Truthiness::Ambiguous)
                    }
                    (
                        Truthiness::AlwaysFalse | Truthiness::Uninhabited,
                        Truthiness::AlwaysFalse | Truthiness::Uninhabited,
                    ) => ControlFlow::Continue(Truthiness::AlwaysFalse),
                });
            truthiness
        }
        // basedpython: a conjunction matches exactly what all of its conjuncts do.
        // Each conjunct is analysed against the incoming subject type rather than
        // against the type its predecessor narrowed to, which can only lose
        // precision, never soundness
        PatternPredicateKind::And(predicates) => predicates
            .iter()
            .map(|predicate| {
                analyze_single_pattern_predicate_kind(db, env, predicate, subject_ty, None)
            })
            .fold(Truthiness::AlwaysTrue, |acc, next| match (acc, next) {
                (Truthiness::AlwaysFalse | Truthiness::Uninhabited, _)
                | (_, Truthiness::AlwaysFalse | Truthiness::Uninhabited) => Truthiness::AlwaysFalse,
                (Truthiness::Ambiguous, _) | (_, Truthiness::Ambiguous) => Truthiness::Ambiguous,
                (Truthiness::AlwaysTrue, Truthiness::AlwaysTrue) => Truthiness::AlwaysTrue,
            }),
        PatternPredicateKind::Class(kind) => {
            let class_ty = match class_pattern_coverage_target(db, env, kind) {
                Type::ClassLiteral(class) => Type::instance(db, env, class.top_materialization(db)),
                Type::SpecialForm(SpecialFormType::CollectionsAbcCallable) => {
                    Type::Callable(CallableType::top(db))
                }
                _ => return Truthiness::Ambiguous,
            };
            let definitely_matched = precomputed_definite_match_ty.unwrap_or_else(|| {
                definite_match_pattern_type_for_subject(db, env, predicate_kind, subject_ty)
            });

            if subject_ty.is_pure_redundant_with(db, env, definitely_matched) {
                Truthiness::AlwaysTrue
            } else if subject_ty.is_disjoint_from(db, env, class_ty) {
                Truthiness::AlwaysFalse
            } else {
                Truthiness::Ambiguous
            }
        }
        PatternPredicateKind::Mapping(kind) => {
            let mapping_ty = mapping_pattern_type(db, env);
            if subject_ty.is_subtype_of(db, env, mapping_ty) {
                if kind.is_irrefutable() {
                    Truthiness::AlwaysTrue
                } else {
                    Truthiness::Ambiguous
                }
            } else if subject_ty.is_disjoint_from(db, env, mapping_ty) {
                Truthiness::AlwaysFalse
            } else {
                Truthiness::Ambiguous
            }
        }
        PatternPredicateKind::Sequence(kind) => {
            // Exact tuples are always eligible for sequence patterns. Avoid projecting their
            // element types into a generic tuple specialization just to establish this fact.
            let is_exact_tuple = |ty: Type<'db>| ty.exact_tuple_instance_spec(db).is_some();
            let is_tuple_subject = match subject_ty {
                Type::Union(union) => union.elements(db).iter().copied().all(is_exact_tuple),
                _ => is_exact_tuple(subject_ty),
            };
            let sequence_ty = sequence_pattern_type_builder(db, env).build();
            if is_tuple_subject || subject_ty.is_subtype_of(db, env, sequence_ty) {
                if kind.is_irrefutable() {
                    Truthiness::AlwaysTrue
                } else {
                    Truthiness::Ambiguous
                }
            } else if subject_ty.is_disjoint_from(db, env, sequence_ty) {
                Truthiness::AlwaysFalse
            } else {
                Truthiness::Ambiguous
            }
        }
        PatternPredicateKind::As(pattern, _) => pattern
            .as_deref()
            .map(|p| {
                analyze_single_pattern_predicate_kind(
                    db,
                    env,
                    p,
                    subject_ty,
                    precomputed_definite_match_ty,
                )
            })
            .unwrap_or(Truthiness::AlwaysTrue),
        PatternPredicateKind::Star(_) => Truthiness::AlwaysTrue,
    }
}

/// Determines whether a statement-level call can return.
///
/// Only a call known to return `Never` is treated as terminal. Unsupported or uncertain callable
/// forms are conservatively treated as returning so that subsequent code remains reachable.
///
/// Cycle recovery conservatively treats the call as returning so that a cyclic type inference
/// dependency cannot make subsequent code unreachable, and it goes on treating it that way for
/// every later round of the cycle rather than only the first.
///
/// The answer a later round reaches is not worth more than the first one, because the only reason
/// a call inside a cycle looks terminal is usually the cycle itself: the signature a function is
/// given before its own inference has finished returns `Never`, and a call returning `Never` is
/// exactly what this query calls terminal. So the rounds alternate — the provisional signature
/// makes the call terminal, that makes the code after it unreachable, that gives the enclosing
/// function a real signature, that makes the call non-terminal, and the round after starts over
/// from the provisional signature again. Neither round ever repeats the one before it, so the
/// iteration salsa runs to reach a fixed point has none to reach and eventually gives up.
///
/// Holding the conservative answer is what keeps that from happening. It costs a call that really
/// does end the program the chance to be recognised as one, but only when it was reached through a
/// cycle, which is where this query could not tell the two apart anyway.
#[salsa::tracked(
    returns(copy),
    cycle_initial = |_, _, _, _| Truthiness::AlwaysTrue,
    cycle_fn = |_, cycle: &salsa::Cycle, previous: &Truthiness, result: Truthiness, _| {
        // A call can determine whether its own target is reachable, as with `sys.exit()` before
        // `import sys` in a loop. Expression inference can lose its previous result when it stops
        // being a cycle head, so widen the predicate itself to ensure convergence. Delay widening
        // to allow the optimistic initial value to resolve to a terminal call.
        if cycle.iteration() > crate::TAINTED_CYCLES {
            previous.or(result)
        } else {
            result
        }
    },
    heap_size = get_size2::GetSize::get_heap_size
)]
pub(crate) fn analyze_non_terminal_call<'db>(
    db: &'db dyn Db,
    call: CallableAndCallExpr<'db>,
) -> Truthiness {
    let env = ProgramEnvironment::from_scope(call.callable(db).scope(db));
    analyze_non_terminal_call_with(db, &env, call)
}

/// [`analyze_non_terminal_call`] in the creation reading `call` is made in
#[salsa::tracked(
    returns(copy),
    cycle_initial = |_, _, _, _| Truthiness::AlwaysTrue,
    cycle_fn = |_, cycle: &salsa::Cycle, previous: &Truthiness, result: Truthiness, _| {
        // A call can determine whether its own target is reachable, as with `sys.exit()` before
        // `import sys` in a loop. Expression inference can lose its previous result when it stops
        // being a cycle head, so widen the predicate itself to ensure convergence. Delay widening
        // to allow the optimistic initial value to resolve to a terminal call.
        if cycle.iteration() > crate::TAINTED_CYCLES {
            previous.or(result)
        } else {
            result
        }
    },
    heap_size = get_size2::GetSize::get_heap_size
)]
fn creation_analyze_non_terminal_call<'db>(
    db: &'db dyn Db,
    call: CallableAndCallExpr<'db>,
) -> Truthiness {
    let env = creation::reading_env(
        db,
        call.callable(db).program(db),
        creation::expression_reading(db, call.call_expr(db)),
    );
    analyze_non_terminal_call_with(db, &env, call)
}

/// [`analyze_non_terminal_call`] as the reading of `env` reads it, see [`creation::reads_own`]
fn analyze_non_terminal_call_in<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    call: CallableAndCallExpr<'db>,
) -> Truthiness {
    if creation::reads_own(db, env, || {
        creation::expression_reading(db, call.call_expr(db))
    }) {
        creation_analyze_non_terminal_call(db, call)
    } else {
        analyze_non_terminal_call(db, call)
    }
}

fn analyze_non_terminal_call_with<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    call: CallableAndCallExpr<'db>,
) -> Truthiness {
    let callable = call.callable(db);
    if call.is_nested(db) {
        return nested_call_returns(db, env, call);
    }
    // We first infer just the type of the callable. In the most likely case that the function is
    // not marked with `NoReturn`, or that it always returns `NoReturn`, doing so allows us to avoid
    // the more expensive work of inferring the entire call expression (which could involve
    // inferring argument types to possibly run the overload selection algorithm). Avoiding this on
    // the happy path is important because these constraints can be very large in number, since we
    // add them on all statement-level function calls.
    let ty = infer_same_file_expression_type_in(db, env, callable, TypeContext::default());

    is_non_terminal_call(db, env, ty, call.is_await(db), || {
        let call_expr = call.call_expr(db);
        let inference = infer_expression_types_in(db, env, call_expr, TypeContext::default());
        let call_node = call_expr.node_ref(db);
        // basedpython: a type variable the call left unsolved is solved to `Never`, which says
        // that the call's result cannot be described — not that the call does not return
        if inference.is_unsolved_typevar_call(call_node) {
            Type::unknown()
        } else {
            inference.expression_type(call_node)
        }
    })
}

/// Shares terminal-call classification between scope reachability and defensive-check exemptions.
/// The result type is only needed when overload selection, generics, or awaiting can affect it.
pub(crate) fn is_non_terminal_call<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
    is_await: bool,
    call_type: impl FnOnce() -> Type<'db>,
) -> Truthiness {
    // Short-circuit for well-known types that are known not to return `Never` when called. Without
    // the short-circuit, we've seen that threads keep blocking each other because they all try to
    // acquire Salsa's `CallableType` lock that ensures each type is only interned once. The lock is
    // so heavily congested because there are only very few dynamic types, in which case Salsa's
    // sharding the locks by value doesn't help much. See <https://github.com/astral-sh/ty/issues/968>.
    if matches!(ty, Type::Dynamic(_)) {
        return Truthiness::AlwaysTrue;
    }

    // `reveal_type` and `assert_type` are type-checker directives that return their argument
    // unchanged; the runtime call always returns. Their generic return type nevertheless
    // specializes to `Never` whenever the argument is `Never` — including when that `Never` is an
    // artifact of inference rather than a claim about control flow. Treating them as terminal
    // would silently mark the rest of the scope unreachable, so every later `reveal_type` reports
    // `Never` and every later diagnostic disappears.
    if let Type::FunctionLiteral(function) = ty
        && matches!(
            function.known(db),
            Some(KnownFunction::RevealType | KnownFunction::AssertType)
        )
    {
        return Truthiness::AlwaysTrue;
    }

    // basedpython: whether a function whose return type is recovered from its body returns is
    // first read off the body's control flow. Recovering the type infers the whole body, and a
    // body reached from a module-level call reads the module's globals, whose visibility depends
    // on whether this very call returns. Only when the control flow leaves the answer open is the
    // recovered type read, below. See `normal_completion`.
    let function = match ty {
        Type::FunctionLiteral(function) => Some(function),
        Type::BoundMethod(method) => method.function(db),
        _ => None,
    };
    if let Some(function) = function
        && let Some(returns @ (Truthiness::AlwaysTrue | Truthiness::AlwaysFalse)) =
            body_recovered_call_returns(db, function, is_await)
    {
        return returns;
    }

    let Some(callables) = ty.try_upcast_to_callable(db, env) else {
        return Truthiness::AlwaysTrue;
    };

    let mut no_overloads_return_never = true;
    let mut all_overloads_return_never = true;
    let mut any_overload_is_generic = false;

    for overload in callables.signatures(db) {
        let returns_never = overload.return_ty.is_equivalent_to(db, env, Type::Never);
        no_overloads_return_never &= !returns_never;
        all_overloads_return_never &= returns_never;
        any_overload_is_generic |= overload.return_ty.has_typevar(db, env);
    }

    if no_overloads_return_never && !any_overload_is_generic && !is_await {
        Truthiness::AlwaysTrue
    } else if all_overloads_return_never || call_type().is_equivalent_to(db, env, Type::Never) {
        Truthiness::AlwaysFalse
    } else {
        Truthiness::AlwaysTrue
    }
}

fn analyze_non_empty_iterable<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    iterable: Expression<'db>,
) -> Truthiness {
    match infer_same_file_expression_type_in(db, env, iterable, TypeContext::default()) {
        Type::KnownInstance(KnownInstanceType::Range(range)) => range.non_emptiness(db),
        _ => Truthiness::Ambiguous,
    }
}

/// the environment of the ordinary reading of the region `expression` is in
fn expression_env<'db>(db: &'db dyn Db, expression: Expression<'db>) -> ProgramEnvironment<'db> {
    ProgramEnvironment::from_scope(expression.scope(db))
}

/// the environment of the creation reading the region `expression` is in is read in
fn creation_expression_env<'db>(
    db: &'db dyn Db,
    expression: Expression<'db>,
) -> ProgramEnvironment<'db> {
    creation::reading_env(
        db,
        expression.program(db),
        creation::expression_reading(db, expression),
    )
}

/// whether the reading of `env` reads `expression` in the creation reading of its region, see
/// [`creation::reads_own`]
fn reads_own_expression<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    expression: Expression<'db>,
) -> bool {
    creation::reads_own(db, env, || creation::expression_reading(db, expression))
}

/// whether the context manager `expression` may swallow what `raised` raises in its `with` body,
/// so the code after the `with` statement may run, as the reading of `env` reads it
fn context_manager_suppresses_in<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    expression: Expression<'db>,
    evaluation_mode: EvaluationMode,
    raised: CheckpointCause<'db>,
) -> bool {
    let creation = reads_own_expression(db, env, expression);
    let swallows = match (creation, evaluation_mode) {
        (false, EvaluationMode::Sync) => sync_context_manager_swallows(db, expression),
        (false, EvaluationMode::Async) => async_context_manager_swallows(db, expression),
        (true, EvaluationMode::Sync) => creation_sync_context_manager_swallows(db, expression),
        (true, EvaluationMode::Async) => creation_async_context_manager_swallows(db, expression),
    };
    let swallowed = match swallows {
        ManagerSwallows::Anything(swallows) => return swallows,
        ManagerSwallows::Exceptions(swallowed) => swallowed,
    };
    if swallowed.is_never() {
        return false;
    }

    let raised = match raised {
        CheckpointCause::Anything => return true,
        CheckpointCause::NameLookup => exceptions::name_lookup_exceptions(db, env),
        CheckpointCause::Raise(exception) if reads_own_expression(db, env, exception) => {
            creation_raise_statement_exception(db, exception)
        }
        CheckpointCause::Raise(exception) => raise_statement_exception(db, exception),
    };
    !raised.is_disjoint_from(db, env, swallowed)
}

/// What a context manager may swallow of an exception raised in its `with` body.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
enum ManagerSwallows<'db> {
    /// whether it may swallow anything at all, read off its exit method's return type under the
    /// typing specification's rule
    Anything(bool),
    /// basedpython: the exceptions it may swallow, where exceptions are tracked
    Exceptions(Type<'db>),
}

/// Cache the whole predicate so repeated reachability walks can reuse one query result
/// instead of looking up the expression's type and suppression behavior separately.
/// Separate sync and async queries use the expression directly as their Salsa key.
#[salsa::tracked(
    returns(copy),
    cycle_initial = |_, _, _, _| ManagerSwallows::Anything(false),
    heap_size = get_size2::GetSize::get_heap_size
)]
fn sync_context_manager_swallows<'db>(
    db: &'db dyn Db,
    expression: Expression<'db>,
) -> ManagerSwallows<'db> {
    let env = expression_env(db, expression);
    context_manager_swallows(db, &env, expression, EvaluationMode::Sync)
}

#[salsa::tracked(
    returns(copy),
    cycle_initial = |_, _, _, _| ManagerSwallows::Anything(false),
    heap_size = get_size2::GetSize::get_heap_size
)]
fn async_context_manager_swallows<'db>(
    db: &'db dyn Db,
    expression: Expression<'db>,
) -> ManagerSwallows<'db> {
    let env = expression_env(db, expression);
    context_manager_swallows(db, &env, expression, EvaluationMode::Async)
}

/// [`sync_context_manager_swallows`] in the creation reading of the region `expression` is in
#[salsa::tracked(
    returns(copy),
    cycle_initial = |_, _, _, _| ManagerSwallows::Anything(false),
    heap_size = get_size2::GetSize::get_heap_size
)]
fn creation_sync_context_manager_swallows<'db>(
    db: &'db dyn Db,
    expression: Expression<'db>,
) -> ManagerSwallows<'db> {
    let env = creation_expression_env(db, expression);
    context_manager_swallows(db, &env, expression, EvaluationMode::Sync)
}

/// [`async_context_manager_swallows`] in the creation reading of the region `expression` is in
#[salsa::tracked(
    returns(copy),
    cycle_initial = |_, _, _, _| ManagerSwallows::Anything(false),
    heap_size = get_size2::GetSize::get_heap_size
)]
fn creation_async_context_manager_swallows<'db>(
    db: &'db dyn Db,
    expression: Expression<'db>,
) -> ManagerSwallows<'db> {
    let env = creation_expression_env(db, expression);
    context_manager_swallows(db, &env, expression, EvaluationMode::Async)
}

fn context_manager_swallows<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    expression: Expression<'db>,
    evaluation_mode: EvaluationMode,
) -> ManagerSwallows<'db> {
    let manager = infer_same_file_expression_type_in(db, env, expression, TypeContext::default());
    if exceptions::tracks_exceptions(db, expression.file(db)) {
        ManagerSwallows::Exceptions(exceptions::manager_may_swallow(
            db,
            env,
            manager,
            evaluation_mode,
        ))
    } else {
        ManagerSwallows::Anything(manager.can_suppress_exceptions(db, env, evaluation_mode))
    }
}

/// What the `raise` statement handed `exception` raises.
///
/// A `with` statement asks this of every `raise` in its body each time the reachability of the
/// code after it is read, and the answer can mean looking into the constructors of the class
/// raised, so it is worked out once. A cycle starts from an exception nothing is known about,
/// which every manager may swallow: that keeps the code after the `with` reachable until the
/// answer settles, rather than treating it as unreachable on a guess.
#[salsa::tracked(
    returns(copy),
    cycle_initial = |_, _, _, _| Type::unknown(),
    heap_size = ruff_memory_usage::heap_size
)]
fn raise_statement_exception<'db>(db: &'db dyn Db, exception: Expression<'db>) -> Type<'db> {
    let env = expression_env(db, exception);
    raised_by_statement(db, &env, exception)
}

/// [`raise_statement_exception`] in the creation reading of the region `exception` is in
#[salsa::tracked(
    returns(copy),
    cycle_initial = |_, _, _, _| Type::unknown(),
    heap_size = ruff_memory_usage::heap_size
)]
fn creation_raise_statement_exception<'db>(
    db: &'db dyn Db,
    exception: Expression<'db>,
) -> Type<'db> {
    let env = creation_expression_env(db, exception);
    raised_by_statement(db, &env, exception)
}

fn raised_by_statement<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    exception: Expression<'db>,
) -> Type<'db> {
    exceptions::raised_exception(
        db,
        env,
        infer_same_file_expression_type_in(db, env, exception, TypeContext::default()),
    )
}

/// the truthiness of the predicate `expression`, as the reading of `env` reads it
fn predicate_truthiness_in<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    expression: Expression<'db>,
) -> Truthiness {
    if reads_own_expression(db, env, expression) {
        creation_predicate_truthiness(db, expression)
    } else {
        infer_predicate_truthiness(db, expression)
    }
}

/// [`infer_predicate_truthiness`] in the creation reading of the region `expression` is in. A
/// predicate in a loop is evaluated in the caller's query, as the ordinary reading's is, to keep
/// an extra query out of the loop's cycle
fn creation_predicate_truthiness<'db>(db: &'db dyn Db, expression: Expression<'db>) -> Truthiness {
    if matches!(
        expression.kind(db),
        ExpressionKind::Predicate { in_loop: true, .. }
    ) {
        evaluate_creation_predicate_truthiness(db, expression)
    } else {
        cached_creation_predicate_truthiness(db, expression)
    }
}

/// Reachability walks can revisit the same predicate for many different bindings.
#[salsa::tracked(
    returns(copy),
    cycle_initial = |_, _, _, _| Truthiness::Ambiguous,
    cycle_fn = |_, cycle: &salsa::Cycle, previous: &Truthiness, result: Truthiness, _| widen_truthiness(cycle, *previous, result),
    heap_size = get_size2::GetSize::get_heap_size
)]
fn cached_creation_predicate_truthiness<'db>(
    db: &'db dyn Db,
    expression: Expression<'db>,
) -> Truthiness {
    evaluate_creation_predicate_truthiness(db, expression)
}

fn evaluate_creation_predicate_truthiness<'db>(
    db: &'db dyn Db,
    expression: Expression<'db>,
) -> Truthiness {
    let ExpressionKind::Predicate { context, .. } = expression.kind(db) else {
        return Truthiness::Ambiguous;
    };
    let env = creation_expression_env(db, expression);
    expression_truthiness(db, &env, expression, context)
}

fn widen_truthiness(cycle: &salsa::Cycle, previous: Truthiness, result: Truthiness) -> Truthiness {
    // A predicate can guard one of its own inputs. Keep both outcomes when iterations disagree,
    // but give the initial ambiguous result a chance to resolve first.
    if cycle.iteration() > crate::TAINTED_CYCLES {
        previous.union(result)
    } else {
        result
    }
}

/// Keep this separate from type inference: `bool(never)` has type `bool`, but cannot produce a
/// boolean outcome. The calling query caches that distinction and widens it during inference cycles.
fn expression_truthiness<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    expression: Expression<'db>,
    context: ExpressionContext,
) -> Truthiness {
    let module = parsed_module(db, expression.python_file(db)).load(db);
    let inference = infer_expression_types_in(db, env, expression, TypeContext::default());
    let node = expression.node_ref(db).node(&module);
    TruthinessAnalyzer::new(
        db,
        env,
        |node| inference.expression_type(node),
        |node| inference.comparison_truthiness(node),
    )
    .truthiness(node, context)
}

/// basedpython: how the predicates of a reachability decision diagram are decided
///
/// the checker decides them by inferring the types they test ([`TypeReading`]). whether a call
/// to a function whose return type is recovered from its body can return is read off the same
/// diagram without inferring any expression (`normal_completion`), where a predicate only types
/// decide is ambiguous. both decide each predicate with [`analyze_predicate`]
pub(crate) trait PredicateReading<'db> {
    /// the environment types are inferred in, or `None` for a reading that infers no expression
    ///
    /// a reading without types answers `Ambiguous` wherever only types could decide, and its
    /// `Ambiguous` then says that it cannot tell, not that the predicate can go either way
    fn types(&self) -> Option<&ProgramEnvironment<'db>>;

    /// whether the statement-level call `call` can return
    fn statement_call(&mut self, call: CallableAndCallExpr<'db>) -> Truthiness;
}

/// the checker's reading of a diagram: every predicate is decided by the types it tests
struct TypeReading<'a, 'db> {
    db: &'db dyn Db,
    env: &'a ProgramEnvironment<'db>,
}

impl<'db> PredicateReading<'db> for TypeReading<'_, 'db> {
    fn types(&self) -> Option<&ProgramEnvironment<'db>> {
        Some(self.env)
    }

    fn statement_call(&mut self, call: CallableAndCallExpr<'db>) -> Truthiness {
        analyze_non_terminal_call_in(self.db, self.env, call)
    }
}

/// walks `constraints` from `id` to the terminals it reaches, deciding each predicate on the way
/// with `reading`
pub(crate) fn evaluate_with_reading<'db>(
    db: &'db dyn Db,
    constraints: &ReachabilityConstraints,
    predicates: &IndexSlice<ScopedPredicateId, Predicate<'db>>,
    id: ScopedReachabilityConstraintId,
    reading: &mut impl PredicateReading<'db>,
) -> Truthiness {
    walk_decision_diagram(constraints, id, |atom| {
        analyze_predicate(db, reading, &predicates[atom])
    })
}

/// basedpython: whether `reachability` is unreachable whatever the environment, for code made
/// unreachable by a call that never returns rather than by a literal `return` or `raise`
///
/// Only the calls are decided — whether each returns, which is read off what its callee
/// declares or its body does — and every other predicate is left open, a `sys.version_info` or
/// `sys.platform` check, `TYPE_CHECKING`, or a condition only the types it tests decide. So code
/// after `exit()` is unreachable in every environment, and code in a branch only a version check
/// rules out is not.
///
/// a boolean operation is read as a type expression, or as a value, as `reads_as_type` says the
/// checker read it
pub(crate) fn is_unreachable_in_every_environment<'db>(
    db: &'db dyn Db,
    use_def: &UseDefMap<'db>,
    reachability: ScopedReachabilityConstraintId,
    reads_as_type: &dyn ReadsAsType<'db>,
) -> bool {
    let predicates = use_def.predicates();
    walk_decision_diagram(use_def.reachability_constraints(), reachability, |atom| {
        let predicate = &predicates[atom];
        match predicate.node {
            PredicateNode::IsNonTerminalCall(call) => {
                analyze_non_terminal_call(db, call).negate_if(!predicate.is_positive)
            }
            PredicateNode::ReadAsType { bool_op, range, .. } => {
                Truthiness::from(reads_as_type.reads_as_type(db, bool_op, range))
                    .negate_if(!predicate.is_positive)
            }
            _ => Truthiness::Ambiguous,
        }
    })
    .is_always_false()
}

/// walks `constraints` from `id` to the terminals it reaches, taking at each node the branch for
/// the truthiness `decide` gives the node's predicate, and returns their reachability
///
/// an uninhabited predicate cannot select either boolean branch, so only paths that bypass it
/// remain reachable. such paths occur in both its true and false branches: both are walked and
/// the result is the conjunction of their reachability. a stack holds pending branches, and a set
/// avoids walking shared suffixes twice. the walk stops as soon as a required branch is
/// unreachable
fn walk_decision_diagram(
    constraints: &ReachabilityConstraints,
    mut id: ScopedReachabilityConstraintId,
    mut decide: impl FnMut(ScopedPredicateId) -> Truthiness,
) -> Truthiness {
    let mut pending = SmallVec::<[ScopedReachabilityConstraintId; 2]>::new();
    let mut seen: Option<FxHashSet<ScopedReachabilityConstraintId>> = None;
    let mut result = Truthiness::AlwaysTrue;

    loop {
        let reachability = if seen.as_mut().is_some_and(|seen| !seen.insert(id)) {
            // Every visited suffix already contributes to the conjunction.
            Truthiness::AlwaysTrue
        } else if let Some(reachability) = terminal_reachability(id) {
            reachability
        } else {
            let node = constraints.get_interior_node(id);
            id = match decide(node.atom()) {
                Truthiness::AlwaysTrue => node.if_true(),
                Truthiness::Ambiguous => node.if_ambiguous(),
                Truthiness::AlwaysFalse => node.if_false(),
                Truthiness::Uninhabited => {
                    // An uninhabited condition cannot take either branch. Retain only paths that
                    // bypass the condition, which are represented in both branches.
                    pending.push(node.if_false());
                    seen.get_or_insert_with(FxHashSet::default);
                    node.if_true()
                }
            };
            continue;
        };

        result = result.and(reachability);
        if result.is_always_false() {
            return result;
        }
        let Some(next) = pending.pop() else {
            return result;
        };
        id = next;
    }
}

/// Evaluate a predicate, returning `Uninhabited` when it cannot produce a boolean outcome.
///
/// Unlike ambiguous truthiness, an uninhabited condition does not make either branch reachable.
/// In particular, treating `Never` as ambiguous can introduce loop bindings that then exclude each
/// other, causing inference to settle on different types depending on file-checking order.
fn analyze_single(db: &dyn Db, env: &ProgramEnvironment<'_>, predicate: &Predicate) -> Truthiness {
    analyze_predicate(db, &mut TypeReading { db, env }, predicate)
}

/// the truthiness of `predicate`, as `reading` decides it
fn analyze_predicate<'db>(
    db: &'db dyn Db,
    reading: &mut impl PredicateReading<'db>,
    predicate: &Predicate<'db>,
) -> Truthiness {
    let _span = tracing::trace_span!("analyze_predicate", ?predicate).entered();

    match predicate.node {
        PredicateNode::Expression(expression) => match reading.types() {
            Some(env) => predicate_truthiness_in(db, env, expression),
            None => analyze_literal_condition(db, expression),
        }
        .negate_if(!predicate.is_positive),
        PredicateNode::ContextManagerSuppresses {
            expression,
            is_async,
            raised,
        } => {
            let Some(env) = reading.types() else {
                return Truthiness::Ambiguous;
            };
            let mode = if is_async {
                EvaluationMode::Async
            } else {
                EvaluationMode::Sync
            };
            Truthiness::from(context_manager_suppresses_in(
                db, env, expression, mode, raised,
            ))
            .negate_if(!predicate.is_positive)
        }
        PredicateNode::IsNonTerminalCall(call) => reading
            .statement_call(call)
            .negate_if(!predicate.is_positive),
        // basedpython: an assertion guard is recorded as an unconditional narrowing
        // constraint, so its truth value is the fact that the call returned
        PredicateNode::AssertsCall(_) => Truthiness::AlwaysTrue.negate_if(!predicate.is_positive),
        PredicateNode::Pattern(inner) => {
            let Some(env) = reading.types() else {
                return Truthiness::Ambiguous;
            };
            analyze_pattern_predicate_in(db, env, inner)
        }
        PredicateNode::FlowAlternative(_) => Truthiness::Ambiguous,
        // basedpython: a reading told what the checker read as a type decides this before it
        // gets here (`PredicateEvaluator`), and every other reads each operation as a value
        PredicateNode::ReadAsType { .. } => {
            Truthiness::AlwaysFalse.negate_if(!predicate.is_positive)
        }
        // basedpython: the capture a bare `case A:` would bind exists only where
        // the name did not resolve to an enum member of the subject
        PredicateNode::CaseNameCapture(capture) => {
            let Some(env) = reading.types() else {
                return Truthiness::Ambiguous;
            };
            Truthiness::from(case_name_pattern_type(db, env, capture.kind(db)).is_none())
                .negate_if(!predicate.is_positive)
        }
        PredicateNode::SubjectElementPattern(subject_element) => {
            let Some(env) = reading.types() else {
                return Truthiness::Ambiguous;
            };
            analyze_pattern_predicate_in(db, env, subject_element.pattern)
        }
        PredicateNode::IsNonEmptyIterable(iterable) => {
            let Some(env) = reading.types() else {
                return Truthiness::Ambiguous;
            };
            analyze_non_empty_iterable(db, env, iterable).negate_if(!predicate.is_positive)
        }
        PredicateNode::StarImportPlaceholder(star_import) => {
            let Some(env) = reading.types() else {
                return Truthiness::Ambiguous;
            };
            let place_table = place_table(db, star_import.import.scope(db));
            let symbol = place_table.symbol(star_import.symbol_id);
            let program_file = star_import.import.referenced_file(db);
            let requires_explicit_reexport = match dunder_all_names(db, program_file) {
                Some(all_names) => {
                    if all_names.contains(symbol.name()) {
                        Some(RequiresExplicitReExport::No)
                    } else {
                        tracing::trace!(
                            "Symbol `{}` (via star import) not found in `__all__` of `{}`",
                            symbol.name(),
                            program_file.file(db).path(db)
                        );
                        return Truthiness::AlwaysFalse;
                    }
                }
                None => None,
            };

            match imported_symbol(
                db,
                env,
                ModuleGlobals::File(program_file),
                symbol.name(),
                requires_explicit_reexport,
            )
            .place
            {
                Place::Defined(DefinedPlace {
                    definedness: Definedness::AlwaysDefined,
                    ..
                }) => Truthiness::AlwaysTrue,
                Place::Defined(DefinedPlace {
                    definedness: Definedness::PossiblyUndefined,
                    ..
                }) => Truthiness::Ambiguous,
                Place::Undefined => Truthiness::AlwaysFalse,
            }
        }
    }
}

/// Evaluate a condition without re-testing intermediate short-circuit results.
///
/// `None` means evaluation cannot produce a result, as for an operand narrowed to `Never`.
/// This differs from ambiguous truthiness: in `flag and raises()`, where `raises()` returns
/// `Never`, only the falsy short-circuit path can complete. For `flag or raises()`, only the
/// truthy path can complete. Callers that cannot represent the absence of a result can
/// conservatively map `None` to [`Truthiness::Ambiguous`]. A leaf answering
/// [`Truthiness::Uninhabited`] is a leaf that cannot produce a result.
fn analyze_condition_expression(
    node: &ast::Expr,
    leaf_truthiness: &impl Fn(&ast::Expr) -> Option<Truthiness>,
) -> Option<Truthiness> {
    match node {
        ast::Expr::BoolOp(ast::ExprBoolOp { op, values, .. }) => {
            let short_circuit = Truthiness::from(op.is_or());
            let mut result = short_circuit.negate();
            for value in values {
                let Some(truthiness) = analyze_condition_expression(value, leaf_truthiness) else {
                    return result.is_ambiguous().then_some(short_circuit);
                };
                if truthiness == short_circuit {
                    return Some(short_circuit);
                }
                if truthiness.is_ambiguous() {
                    result = Truthiness::Ambiguous;
                }
            }
            Some(result)
        }
        ast::Expr::UnaryOp(ast::ExprUnaryOp {
            op: ast::UnaryOp::Not,
            operand,
            ..
        }) => analyze_condition_expression(operand, leaf_truthiness).map(Truthiness::negate),
        ast::Expr::If(ast::ExprIf {
            test, body, orelse, ..
        }) => match analyze_condition_expression(test, leaf_truthiness)? {
            Truthiness::AlwaysTrue => analyze_condition_expression(body, leaf_truthiness),
            Truthiness::AlwaysFalse => analyze_condition_expression(orelse, leaf_truthiness),
            Truthiness::Ambiguous => {
                let body_truthiness = analyze_condition_expression(body, leaf_truthiness);
                let orelse_truthiness = analyze_condition_expression(orelse, leaf_truthiness);
                match (body_truthiness, orelse_truthiness) {
                    (None, truthiness) | (truthiness, None) => truthiness,
                    (Some(body), Some(orelse)) => Some(if body == orelse {
                        body
                    } else {
                        Truthiness::Ambiguous
                    }),
                }
            }
            Truthiness::Uninhabited => None,
        },
        _ => leaf_truthiness(node).filter(|truthiness| !truthiness.is_uninhabited()),
    }
}

/// basedpython: the truthiness of a condition read without types, where only a literal whose
/// type states its truthiness counts: `True`, `False`, `None`, an integer, a string or bytes.
/// types would decide those the same way
fn analyze_literal_condition(db: &dyn Db, condition: Expression<'_>) -> Truthiness {
    let module = parsed_module(db, condition.python_file(db)).load(db);
    literal_condition_truthiness(condition.node_ref(db).node(&module))
}

/// [`analyze_literal_condition`] of the condition `condition`
pub(crate) fn literal_condition_truthiness(condition: &ast::Expr) -> Truthiness {
    analyze_condition_expression(condition, &|leaf| {
        Some(match leaf {
            ast::Expr::BooleanLiteral(literal) => Truthiness::from(literal.value),
            ast::Expr::NoneLiteral(_) => Truthiness::AlwaysFalse,
            ast::Expr::NumberLiteral(ast::ExprNumberLiteral {
                value: ast::Number::Int(int),
                ..
            }) => Truthiness::from(*int != 0),
            ast::Expr::StringLiteral(literal) => Truthiness::from(!literal.value.is_empty()),
            ast::Expr::BytesLiteral(literal) => Truthiness::from(!literal.value.is_empty()),
            _ => Truthiness::Ambiguous,
        })
    })
    .unwrap_or(Truthiness::Ambiguous)
}

/// Check whether a diagnostic emitted at `range` is in reachable code, considering both
/// scope reachability and statement-level reachability within the scope.
pub(crate) fn is_range_reachable<'db>(
    db: &'db dyn Db,
    index: &SemanticIndex<'db>,
    scope_id: FileScopeId,
    range: TextRange,
) -> bool {
    index.ancestor_scopes(scope_id).all(|(scope_id, _)| {
        let use_def = index.use_def_map(db, scope_id);
        use_def
            .reachability_constraints_for(range)
            .all(|constraint| is_reachable(db, use_def, constraint))
    })
}

/// basedpython: [`is_range_reachable`], with every boolean operation `reads_as_type` says the
/// checker read as a type expression evaluating all its operands, as the union `a: 1 or 2`
/// does, where read as a value `1 or 2` never evaluates `2`
pub(crate) fn is_range_reachable_reading<'db>(
    db: &'db dyn Db,
    index: &SemanticIndex<'db>,
    scope_id: FileScopeId,
    range: TextRange,
    reads_as_type: &dyn ReadsAsType<'db>,
) -> bool {
    index.ancestor_scopes(scope_id).all(|(scope_id, _)| {
        let use_def = index.use_def_map(db, scope_id);
        use_def
            .reachability_constraints_for(range)
            .all(|constraint| is_reachable_reading(db, use_def, constraint, reads_as_type))
    })
}

/// basedpython: [`is_reachable`], reading the boolean operations `reads_as_type` says the checker
/// read as type expressions as [`is_range_reachable_reading`] does
pub(crate) fn is_reachable_reading<'db>(
    db: &'db dyn Db,
    use_def: &UseDefMap<'db>,
    reachability: ScopedReachabilityConstraintId,
    reads_as_type: &dyn ReadsAsType<'db>,
) -> bool {
    evaluate_reachability_constraint_reading(
        db,
        use_def.reachability_constraints(),
        use_def.predicates(),
        reachability,
        None,
        Some(reads_as_type),
    )
    .may_be_true()
}

/// Returns whether control flow can reach the end of `scope`.
///
/// This can be used to check if a function can implicitly return `None`.
pub(crate) fn is_end_of_scope_reachable<'db>(db: &'db dyn Db, scope: ScopeId<'db>) -> bool {
    let use_def = use_def_map(db, scope);
    is_reachable(db, use_def, use_def.end_of_scope_reachability())
}

pub(crate) fn is_reachable<'db>(
    db: &'db dyn Db,
    use_def: &UseDefMap<'db>,
    reachability: ScopedReachabilityConstraintId,
) -> bool {
    evaluate_reachability(db, use_def, reachability).may_be_true()
}

pub(crate) fn binding_reachability<'db, 'map>(
    db: &'db dyn Db,
    use_def: &'map UseDefMap<'db>,
    binding: &BindingWithConstraints<'map, 'db>,
) -> Truthiness {
    evaluate_reachability(db, use_def, binding.reachability_constraint)
}

pub(crate) fn evaluate_reachability(
    db: &dyn Db,
    use_def: &UseDefMap,
    reachability: ScopedReachabilityConstraintId,
) -> Truthiness {
    use_def
        .reachability_constraints()
        .evaluate(db, use_def.predicates(), reachability)
}

/// Returns the predicate outcomes required for normal module exit, indexed by predicate ID.
///
/// The decision diagram tests predicates in descending ID order. Keep the next node on each
/// possible path, merging shared suffixes. An outcome is required if all paths are waiting
/// at the same predicate and only one outcome can reach the end. For example, `if flag: raise`
/// requires `flag` to be false. In `if flag: stop()`, the path that skips the call can reach
/// the end regardless of whether `stop()` returns.
///
/// We only need the two runtime outcomes here. An ambiguous test can take either branch.
/// Once a path reaches a live terminal it bypasses every remaining predicate.
#[salsa::tracked(returns(deref), heap_size = get_size2::GetSize::get_heap_size)]
fn module_initialization_predicates<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
) -> Box<[Option<bool>]> {
    let use_def = use_def_map(db, scope);
    let constraints = use_def.reachability_constraints();
    let end = use_def.end_of_scope_reachability();
    if terminal_reachability(end).is_some() {
        return Box::default();
    }
    let root = constraints.get_interior_node(end);
    let mut pending = BTreeMap::from([(root.atom(), FxHashSet::from_iter([root]))]);
    let mut required = Vec::new();
    while let Some((atom, nodes)) = pending.pop_last() {
        if pending.is_empty() {
            const FALSE: ScopedReachabilityConstraintId =
                ScopedReachabilityConstraintId::ALWAYS_FALSE;
            let can_be_true = nodes.iter().any(|node| node.if_true() != FALSE);
            let can_be_false = nodes.iter().any(|node| node.if_false() != FALSE);
            if can_be_true != can_be_false {
                if required.is_empty() {
                    required.resize(atom.index() + 1, None);
                }
                required[atom.index()] = Some(can_be_true);
            }
        }
        for child in nodes
            .into_iter()
            .flat_map(|node| [node.if_true(), node.if_false()])
        {
            match terminal_reachability(child) {
                Some(Truthiness::AlwaysFalse) => {}
                Some(_) => return required.into_boxed_slice(),
                None => {
                    let node = constraints.get_interior_node(child);
                    pending.entry(node.atom()).or_default().insert(node);
                }
            }
        }
    }
    required.into_boxed_slice()
}

#[derive(Default)]
struct TruthinessCache(RefCell<Vec<Option<Truthiness>>>);

impl TruthinessCache {
    fn get_or_evaluate(&self, index: usize, evaluate: impl FnOnce() -> Truthiness) -> Truthiness {
        if let Some(value) = self.0.borrow().get(index).copied().flatten() {
            return value;
        }
        let value = evaluate();
        let mut entries = self.0.borrow_mut();
        if entries.len() <= index {
            entries.resize(index + 1, None);
        }
        entries[index] = Some(value);
        value
    }
}

/// Inference-local cache for static reachability evaluations.
///
/// Place lookup may evaluate the same reachability constraint many times while inferring a single
/// region: once for declarations, again for bindings, and again while recursively looking up
/// related places. Those evaluations can in turn infer predicate truthiness, so reusing the result
/// avoids repeating non-trivial work.
///
/// A region may visit only a few constraints in a large graph. Store the results by
/// graph address and local ID because constraint IDs are only unique within a graph.
/// Within the primary scope, distinct paths can test the same predicate, so also
/// cache its truthiness for the lifetime of this inference, including during cycles.
pub(crate) struct ReachabilityEvaluationCache<'db> {
    primary_scope: ScopeId<'db>,
    primary_constraints: usize,
    primary_predicates: TruthinessCache,
    required_outcomes: &'db [Option<bool>],
    entries: RefCell<FxHashMap<(usize, ScopedReachabilityConstraintId), Truthiness>>,
    /// basedpython: the boolean operations the region read as type expressions, recorded before
    /// any operand of one is inferred, so every place read inside an operand sees every binding
    /// a union's operands do
    type_read_bool_ops: RefCell<FxHashSet<NodeIndex>>,
    /// basedpython: the boolean operations an evaluation answered as values before the region
    /// read them as types, as the value inference of a `TypeForm` argument does before the
    /// argument is read as a type
    value_read_bool_ops: RefCell<FxHashSet<NodeIndex>>,
    /// basedpython: how the region takes the boolean operations enclosing the node it starts
    /// from, `None` for a region no operation encloses
    enclosing: Option<Rc<EnclosingReading<'db>>>,
    /// basedpython: the checkpoints whose readings answered as values have been added to
    /// `value_read_bool_ops`
    consulted_checkpoints: RefCell<FxHashSet<CheckpointKey<'db>>>,
    /// basedpython: whether a narrowing took every operation as a value, which reads as a value
    /// any operation the region has yet to record
    narrowed_every_operation_as_value: Cell<bool>,
}

impl<'db> ReadsAsType<'db> for ReachabilityEvaluationCache<'db> {
    fn reads_as_type(&self, db: &'db dyn Db, bool_op: NodeIndex, range: TextRange) -> bool {
        if let Some(enclosing) = &self.enclosing
            && let Some(read_as_type) = enclosing.reads_as_type(db, bool_op, range)
        {
            return read_as_type;
        }
        let read_as_type = self.type_read_bool_ops.borrow().contains(&bool_op);
        if !read_as_type {
            self.value_read_bool_ops.borrow_mut().insert(bool_op);
        }
        read_as_type
    }

    fn reads_every_operation_as_value(&self, db: &'db dyn Db) -> bool {
        let every = self.type_read_bool_ops.borrow().is_empty()
            && self
                .enclosing
                .as_deref()
                .is_none_or(|enclosing| !enclosing.reads_any_as_type(db));
        if every {
            self.narrowed_every_operation_as_value.set(true);
        }
        every
    }

    // a suffix can hold the reading atom of every operation before it in the scope, and a region
    // takes the same checkpoints many times, so the operations a checkpoint answers as values are
    // recorded the first time the region takes it
    fn reads_each_as_value(
        &self,
        db: &'db dyn Db,
        checkpoint: CheckpointKey<'db>,
        predicates: &IndexSlice<ScopedPredicateId, Predicate<'db>>,
        readings: &[ScopedPredicateId],
    ) -> bool {
        let fresh = !self.consulted_checkpoints.borrow().contains(&checkpoint);
        let mut value_read = Vec::new();
        for &id in readings {
            let Some((bool_op, range)) = reading_operation(&predicates[id]) else {
                continue;
            };
            if let Some(enclosing) = &self.enclosing
                && let Some(read_as_type) = enclosing.reads_as_type(db, bool_op, range)
            {
                if read_as_type {
                    return false;
                }
                continue;
            }
            if self.type_read_bool_ops.borrow().contains(&bool_op) {
                return false;
            }
            if fresh {
                value_read.push(bool_op);
            }
        }
        if fresh {
            self.consulted_checkpoints.borrow_mut().insert(checkpoint);
            self.value_read_bool_ops.borrow_mut().extend(value_read);
        }
        true
    }
}

impl<'db> ReachabilityEvaluationCache<'db> {
    /// Creates a cache optimized for the use-def map of `primary_scope`.
    ///
    /// `primary_constraints` must be the reachability graph for `primary_scope`'s use-def map. The
    /// cache uses the graph's address to decide whether to share predicate evaluations.
    pub(crate) fn new(
        primary_scope: ScopeId<'db>,
        primary_constraints: &ReachabilityConstraints,
        enclosing: Option<Rc<EnclosingReading<'db>>>,
    ) -> Self {
        Self {
            primary_scope,
            enclosing,
            primary_constraints: std::ptr::from_ref(primary_constraints).addr(),
            primary_predicates: TruthinessCache::default(),
            required_outcomes: &[],
            entries: RefCell::new(FxHashMap::default()),
            type_read_bool_ops: RefCell::default(),
            value_read_bool_ops: RefCell::default(),
            consulted_checkpoints: RefCell::default(),
            narrowed_every_operation_as_value: Cell::new(false),
        }
    }

    /// basedpython: records that the region reads `bool_op` as a type expression, answering
    /// whether an evaluation already answered it as a value, so that anything the region
    /// inferred from that answer is stale
    pub(crate) fn record_type_read_bool_op(&self, bool_op: NodeIndex) -> bool {
        let first = self.type_read_bool_ops.borrow_mut().insert(bool_op);
        // `|`, so the flag is cleared where the operation was also answered as a value
        let stale = self.value_read_bool_ops.borrow_mut().remove(&bool_op)
            | (first && self.narrowed_every_operation_as_value.replace(false));
        if stale {
            self.entries.borrow_mut().clear();
        }
        stale
    }

    /// Creates a separate cache for export lookup when normal completion implies predicates.
    pub(crate) fn for_import(
        db: &'db dyn Db,
        scope: ScopeId<'db>,
        use_def: &UseDefMap<'db>,
    ) -> Option<Self> {
        if terminal_reachability(use_def.end_of_scope_reachability()).is_some() {
            return None;
        }
        let required_outcomes = module_initialization_predicates(db, scope);
        (!required_outcomes.is_empty()).then(|| Self {
            required_outcomes,
            ..Self::new(scope, use_def.reachability_constraints(), None)
        })
    }

    /// Evaluates `id`, reusing a cached result when possible.
    ///
    /// Trivial constraint IDs return immediately and are not stored.
    fn evaluate(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        constraints: &ReachabilityConstraints,
        predicates: &IndexSlice<ScopedPredicateId, Predicate<'db>>,
        id: ScopedReachabilityConstraintId,
    ) -> Truthiness {
        if let Some(reachability) = terminal_reachability(id) {
            return reachability;
        }

        let graph = std::ptr::from_ref(constraints).addr();
        let key = (graph, id);
        if let Some(result) = self.entries.borrow().get(&key).copied() {
            return result;
        }

        let result =
            evaluate_reachability_constraint_in(db, env, constraints, predicates, id, Some(self));
        self.entries.borrow_mut().insert(key, result);
        result
    }
}

/// Evaluates a reachability constraint as the reading of `env` reads it, optionally using an
/// inference-local cache.
pub(crate) fn evaluate_reachability_with_cache<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    cache: Option<&ReachabilityEvaluationCache<'db>>,
    constraints: &ReachabilityConstraints,
    predicates: &IndexSlice<ScopedPredicateId, Predicate<'db>>,
    id: ScopedReachabilityConstraintId,
) -> Truthiness {
    if let Some(cache) = cache {
        cache.evaluate(db, env, constraints, predicates, id)
    } else if creation::is_statement_reading(db, env) {
        evaluate_in_statement_reading(db, env, constraints, predicates, id)
    } else {
        constraints.evaluate(db, predicates, id)
    }
}

/// [`evaluate_reachability_constraint`] as the reading of `env` reads it
fn evaluate_reachability_constraint_in<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    constraints: &ReachabilityConstraints,
    predicates: &IndexSlice<ScopedPredicateId, Predicate<'db>>,
    id: ScopedReachabilityConstraintId,
    cache: Option<&ReachabilityEvaluationCache<'db>>,
) -> Truthiness {
    if creation::is_statement_reading(db, env) {
        evaluate_in_statement_reading(db, env, constraints, predicates, id)
    } else {
        evaluate_reachability_constraint(db, constraints, predicates, id, cache)
    }
}

/// walks `constraints` from `id`, deciding each predicate as the creation reading of a
/// statement, `env`, reads it
///
/// what the ordinary queries of a scope cache, its checkpoints, is what the scope's own reading
/// answers, which can't stand in for what a statement reading reads there, so this walks the
/// whole diagram
fn evaluate_in_statement_reading<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    constraints: &ReachabilityConstraints,
    predicates: &IndexSlice<ScopedPredicateId, Predicate<'db>>,
    id: ScopedReachabilityConstraintId,
) -> Truthiness {
    let mut reading = StatementReading { db, env };
    reading.walk(constraints, predicates, id)
}

/// the reading of a diagram by the creation reading of a statement (see
/// [`evaluate_in_statement_reading`])
struct StatementReading<'a, 'db> {
    db: &'db dyn Db,
    env: &'a ProgramEnvironment<'db>,
}

impl<'db> StatementReading<'_, 'db> {
    fn walk(
        &mut self,
        constraints: &ReachabilityConstraints,
        predicates: &IndexSlice<ScopedPredicateId, Predicate<'db>>,
        id: ScopedReachabilityConstraintId,
    ) -> Truthiness {
        let db = self.db;
        walk_decision_diagram(constraints, id, |atom| {
            analyze_predicate(db, self, &predicates[atom])
        })
    }
}

impl<'db> PredicateReading<'db> for StatementReading<'_, 'db> {
    fn types(&self) -> Option<&ProgramEnvironment<'db>> {
        Some(self.env)
    }

    fn statement_call(&mut self, call: CallableAndCallExpr<'db>) -> Truthiness {
        analyze_non_terminal_call_in(self.db, self.env, call)
    }
}

/// basedpython: walks `constraints` from `id` as the checker does, except that every
/// statement-level call is taken to return
///
/// whether code after a call is reached then never asks what the call does, which may infer the
/// body of the function it calls: a question asked from that body is answered without it
pub(crate) fn evaluate_assuming_calls_return<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    constraints: &ReachabilityConstraints,
    predicates: &IndexSlice<ScopedPredicateId, Predicate<'db>>,
    id: ScopedReachabilityConstraintId,
) -> Truthiness {
    let mut reading = CallsReturnReading { db, env };
    reading.walk(constraints, predicates, id)
}

/// the reading of a diagram that takes every statement-level call to return (see
/// [`evaluate_assuming_calls_return`])
struct CallsReturnReading<'a, 'db> {
    db: &'db dyn Db,
    env: &'a ProgramEnvironment<'db>,
}

impl<'db> CallsReturnReading<'_, 'db> {
    fn walk(
        &mut self,
        constraints: &ReachabilityConstraints,
        predicates: &IndexSlice<ScopedPredicateId, Predicate<'db>>,
        id: ScopedReachabilityConstraintId,
    ) -> Truthiness {
        let db = self.db;
        walk_decision_diagram(constraints, id, |atom| {
            analyze_predicate(db, self, &predicates[atom])
        })
    }
}

impl<'db> PredicateReading<'db> for CallsReturnReading<'_, 'db> {
    fn types(&self) -> Option<&ProgramEnvironment<'db>> {
        Some(self.env)
    }

    fn statement_call(&mut self, _call: CallableAndCallExpr<'db>) -> Truthiness {
        Truthiness::AlwaysTrue
    }
}

pub(crate) trait DeclarationsIteratorExtension<'db> {
    /// Returns whether every reachable declaration is an annotated assignment.
    ///
    /// Unbound entries and unreachable definitions do not affect the result. This distinguishes
    /// attribute annotations from other declarations, such as methods, imports, and nested classes.
    fn contains_only_annotated_assignments(self, db: &'db dyn Db) -> bool;

    fn any_reachable(
        self,
        db: &'db dyn Db,
        predicate: impl FnMut(DefinitionState<'db>) -> bool,
    ) -> bool;

    /// Return the first reachable definition, skipping undeclared and deleted entries.
    fn first_reachable_definition(self, db: &'db dyn Db) -> Option<Definition<'db>>;

    /// Return the order of the first reachable declaration that matches the predicate.
    fn first_reachable_declaration_order(
        self,
        db: &'db dyn Db,
        predicate: impl FnMut(DefinitionState<'db>) -> bool,
    ) -> Option<ScopedDefinitionId>;
}

impl<'db> DeclarationsIteratorExtension<'db> for DeclarationsIterator<'_, 'db> {
    fn contains_only_annotated_assignments(self, db: &'db dyn Db) -> bool {
        !self.any_reachable(db, |declaration| {
            declaration.is_defined_and(|definition| {
                !matches!(definition.kind(db), DefinitionKind::AnnotatedAssignment(_))
            })
        })
    }

    fn any_reachable(
        self,
        db: &'db dyn Db,
        mut predicate: impl FnMut(DefinitionState<'db>) -> bool,
    ) -> bool {
        find_map_reachable(db, self, |decl| predicate(decl.declaration).then_some(())).is_some()
    }

    fn first_reachable_definition(self, db: &'db dyn Db) -> Option<Definition<'db>> {
        find_map_reachable(db, self, |decl| decl.declaration.definition())
    }

    fn first_reachable_declaration_order(
        self,
        db: &'db dyn Db,
        mut predicate: impl FnMut(DefinitionState<'db>) -> bool,
    ) -> Option<ScopedDefinitionId> {
        find_map_reachable(db, self, |decl| {
            predicate(decl.declaration).then_some(decl.declaration_order)
        })
    }
}

/// Filter candidates before evaluating reachability, which can trigger type inference.
fn find_map_reachable<'db, T>(
    db: &'db dyn Db,
    mut declarations: DeclarationsIterator<'_, 'db>,
    mut f: impl FnMut(&DeclarationWithConstraint<'db>) -> Option<T>,
) -> Option<T> {
    let predicates = declarations.predicates();
    let constraints = declarations.reachability_constraints();
    declarations.find_map(|decl| {
        let value = f(&decl)?;
        (!constraints
            .evaluate(db, predicates, decl.reachability_constraint)
            .is_always_false())
        .then_some(value)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::tests::setup_db;
    use ruff_db::files::system_path_to_file;
    use ruff_db::system::DbWithWritableSystem as _;
    use ty_python_core::narrowing_constraints::InteriorNode;
    use ty_python_core::predicate::Predicates;

    #[test]
    fn sparse_paths_reuse_checkpoint_segments() {
        const LENGTH: usize = 1024;
        const STRIDE: usize = 256;
        let levels = (LENGTH * STRIDE).ilog2() as usize;
        let mut cached = FxHashSet::default();
        let mut visits = 0;

        // Evaluate every prefix, starting with the full path and an empty checkpoint cache.
        // Simplifying no-op branches can leave gaps of arbitrary size between predicate IDs.
        for length in (1..=LENGTH).rev() {
            let mut boundary = CheckpointBoundary::default();
            let mut mask = INITIAL_CHECKPOINT_MASK;
            let mut lookups = 0;
            let mut cold = true;
            for index in (0..length).rev() {
                let predicate = ScopedPredicateId::new(STRIDE * index + 1);
                if boundary.crossed(predicate, mask) {
                    lookups += 1;
                    mask <<= CHECKPOINT_MASK_SHIFT;
                    cold = cached.insert((predicate, mask));
                    boundary = CheckpointBoundary::default();
                    // The next segment starts at the predicate that crossed the boundary.
                    assert!(!boundary.crossed(predicate, mask));
                }
                // Only the first lookup of a segment evaluates its predicates.
                visits += usize::from(cold);
            }
            assert!(lookups <= levels);
        }

        // Sharing aligned segments should keep the average work to a short walk per level.
        let interval = REACHABILITY_CHECKPOINT_INTERVAL as usize;
        assert!(visits <= LENGTH * interval * levels);
    }

    #[test]
    fn non_terminal_call_range_recovers_cross_file_cycle() -> anyhow::Result<()> {
        let mut db = setup_db();
        let calls = "        other.target.ping()\n".repeat(NON_TERMINAL_CALL_CHUNK_SIZE + 1);
        let a = format!(
            r#"from b import B

class A:
    def setup(self, other: B) -> None:
{calls}        self.target = TargetA()

class TargetA:
    def ping(self) -> None: ...
"#
        );
        let b = format!(
            r#"from a import A

class B:
    def setup(self, other: A) -> None:
{calls}        self.target = TargetB()

class TargetB:
    def ping(self) -> None: ...
"#
        );
        db.write_files([("/src/a.py", a.as_str()), ("/src/b.py", b.as_str())])?;

        let file = system_path_to_file(&db, "/src/a.py").unwrap();
        let program_file = ProgramFile::new(&db, file, db.program_environment().program(&db));
        let index = semantic_index(&db, program_file);
        let class_scope = index
            .child_scopes(FileScopeId::global())
            .find(|(_, scope)| scope.node().as_class().is_some())
            .unwrap()
            .0;
        let setup_scope = index
            .child_scopes(class_scope)
            .find(|(_, scope)| scope.node().as_function().is_some())
            .unwrap()
            .0
            .to_scope_id(&db, program_file);

        // Enter the range directly so it becomes the cycle head when inferring `other.target`
        // reaches the other module and then re-enters this scope.
        analyze_non_terminal_call_range(&db, setup_scope, 0, 0);
        Ok(())
    }

    #[test]
    fn non_terminal_call_range_invalidates_when_callable_changes() -> anyhow::Result<()> {
        fn end_reachability<'db>(db: &'db dyn Db, scope: ScopeId<'db>) -> Truthiness {
            let use_def = use_def_map(db, scope);
            let constraints = use_def.reachability_constraints();
            let predicates = use_def.predicates();
            let end = use_def.end_of_scope_reachability();
            let uncached = evaluate_reachability_constraint(db, constraints, predicates, end, None);
            let env = ProgramEnvironment::from_scope(scope);
            let cached = ReachabilityEvaluationCache::new(scope, constraints, None).evaluate(
                db,
                &env,
                constraints,
                predicates,
                end,
            );
            assert_eq!(cached, uncached);
            uncached
        }

        let mut db = setup_db();
        // Only the first call depends on the edited module. Place it in a complete call
        // range and a cached reachability segment when evaluating the end of the scope.
        let source = format!(
            "from dependency import callback\n\ndef f() -> None:\n    callback()\n{}",
            "    print()\n".repeat(4 * NON_TERMINAL_CALL_CHUNK_SIZE)
        );
        db.write_files([
            ("/src/dependency.py", "def callback() -> None: ..."),
            ("/src/test.py", source.as_str()),
        ])?;

        let file = system_path_to_file(&db, "/src/test.py").unwrap();
        let function_scope = {
            let program_file = ProgramFile::new(&db, file, db.program_environment().program(&db));
            let index = semantic_index(&db, program_file);
            index.child_scopes(FileScopeId::global()).next().unwrap().0
        };
        {
            let program_file = ProgramFile::new(&db, file, db.program_environment().program(&db));
            let scope = function_scope.to_scope_id(&db, program_file);
            assert!(end_reachability(&db, scope).may_be_true());
        }

        db.write_file(
            "/src/dependency.py",
            "from typing import NoReturn\ndef callback() -> NoReturn: ...",
        )?;

        let program_file = ProgramFile::new(&db, file, db.program_environment().program(&db));
        let scope = function_scope.to_scope_id(&db, program_file);
        assert!(end_reachability(&db, scope).is_always_false());
        Ok(())
    }

    #[test]
    fn deep_constraint_projection_does_not_overflow() -> anyhow::Result<()> {
        const DEPTH: usize = 100_000;

        let handle = std::thread::Builder::new()
            .name("deep-narrowing-projection".into())
            .stack_size(ruff_db::STACK_SIZE)
            .spawn(|| -> anyhow::Result<()> {
                let mut db = setup_db();
                db.write_dedented(
                    "/src/test.py",
                    r#"
                    def f(x: int, flag: bool) -> None:
                        if flag:
                            y = x
                    "#,
                )?;

                let file = system_path_to_file(&db, "/src/test.py").unwrap();
                let program_file =
                    ProgramFile::new(&db, file, db.program_environment().program(&db));
                let index = semantic_index(&db, program_file);
                let function_scope = index.child_scopes(FileScopeId::global()).next().unwrap().0;
                let use_def = index.use_def_map(&db, function_scope);
                let predicate = use_def
                    .predicates()
                    .iter()
                    .find(|predicate| matches!(predicate.node, PredicateNode::Expression(_)))
                    .unwrap();
                let predicates: Predicates = std::iter::repeat_n(*predicate, DEPTH).collect();

                // Build `p99_999 or ... or p0`. Each predicate concerns `flag`, so projecting the
                // graph for `x` removes every interior node and leaves `ALWAYS_TRUE`.
                let nodes = (0..DEPTH)
                    .map(|index| InteriorNode {
                        atom: ScopedPredicateId::new(index),
                        if_true: ScopedNarrowingConstraint::ALWAYS_TRUE,
                        if_uncertain: if index == 0 {
                            ScopedNarrowingConstraint::ALWAYS_FALSE
                        } else {
                            ScopedNarrowingConstraint::new(index - 1)
                        },
                        if_false: ScopedNarrowingConstraint::ALWAYS_FALSE,
                    })
                    .collect();
                let constraints = NarrowingConstraints::from_test_nodes(nodes);
                let x = index.place_table(function_scope).symbol_id("x").unwrap();
                let env = db.program_environment();
                let evaluator = use_def.narrowing_evaluator(ScopedNarrowingConstraint::ALWAYS_TRUE);
                let mut projector = NarrowingProjector::new(
                    &db,
                    &env,
                    &constraints,
                    PredicateEvaluator::uncached(&predicates, &[]),
                    evaluator.predicate_narrowing_targets(),
                    ScopedPlaceId::Symbol(x),
                    Type::unknown(),
                );

                assert_eq!(
                    projector.project(
                        ScopedNarrowingConstraint::new(DEPTH - 1),
                        super::ProjectionRoot::Checkpoint
                    ),
                    ProjectedNarrowingNodeId::ALWAYS_TRUE
                );
                Ok(())
            })?;

        handle.join().expect("projection thread panicked")
    }

    #[test]
    fn late_capture_in_large_match() -> anyhow::Result<()> {
        let handle = std::thread::Builder::new()
            .name("late-match-capture".into())
            .stack_size(ruff_db::STACK_SIZE)
            .spawn(|| -> anyhow::Result<()> {
                let mut db = setup_db();
                // Repeating `None` keeps the type small. With no earlier captures,
                // ty first needs the remaining type when it reaches `rest`.
                let cases = "        case None: pass\n".repeat(20_000);
                db.write_file(
                    "/src/test.py",
                    format!(
                        "from typing_extensions import assert_type
def f(x: int | str | None):
    match x:
{cases}        case str(): pass
        case rest: assert_type(rest, int)"
                    ),
                )?;
                let file = system_path_to_file(&db, "/src/test.py")?;
                let diagnostics = db.check_file(file);
                assert!(diagnostics.is_empty(), "{diagnostics:#?}");
                Ok(())
            })?;

        handle.join().expect("match inference thread panicked")
    }
}
