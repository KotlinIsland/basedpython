//! # Narrowing constraints
//!
//! When building a semantic index for a file, we associate each binding with a narrowing
//! constraint, which constrains the type of the binding's place. A binding can be associated with
//! a different narrowing constraint at different points in a file. See the `use_def` module for
//! more details.
//!
//! A narrowing constraint is a boolean formula over predicates such as `isinstance(x, A)`.
//! Internally, we store these formulas in a ternary decision diagram (TDD). Each interior node has
//! three outgoing edges:
//!
//! - `if_true` applies when the predicate is true.
//! - `if_false` applies when the predicate is false.
//! - `if_uncertain` applies either way.
//!
//! Despite its name, `if_uncertain` does not mean that the predicate's value is unknown. It is a
//! "don't care" edge: the formula on that edge does not depend on the predicate. A node represents
//! this formula:
//!
//! ```text
//! if_uncertain OR (predicate AND if_true) OR (NOT predicate AND if_false)
//! ```
//!
//! The extra edge keeps repeated unions small. For example, `A OR B` can store `A` once on `B`'s
//! `if_uncertain` edge instead of copying `A` into both of `B`'s other edges.
//!
//! We also absorb redundant cofactors when constructing TDD nodes. This is especially useful for
//! the continuation of a large `if`/`elif` chain. Each branch has narrowing constraints of the
//! form `A`, `NOT A AND B`, `NOT A AND NOT B AND C`, and so on. The continuation combines those
//! branch constraints with `OR`. The negative part of each branch constraint is redundant in that
//! union because it is already covered by the earlier positive branches. These negative prefixes
//! are cofactors of the earlier positive alternatives and can be absorbed. For example,
//! `A OR (NOT A AND B)` simplifies to `A OR B`.

use std::cmp::Ordering;

use ruff_index::Idx;
use rustc_hash::FxHashMap;

use crate::ast_ids::ScopedUseId;
use crate::interned_nodes::{BinaryConstraintCache, ConstraintId, DecisionDiagram, InternedNodes};
use crate::predicate::{ReaderAtoms, ScopedPredicateId};
use crate::rank::RankBitBox;
use crate::scope::FileScopeId;
use crate::use_def::BindingsSnapshotId;

/// The ID of a narrowing formula within one scope.
///
/// `ALWAYS_TRUE` means that no narrowing applies. `ALWAYS_FALSE` means that the path is
/// impossible.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, get_size2::GetSize)]
pub struct ScopedNarrowingConstraint(u32);

impl ScopedNarrowingConstraint {
    pub const ALWAYS_TRUE: Self = Self(u32::MAX);
    pub const ALWAYS_FALSE: Self = Self(u32::MAX - 1);

    pub fn is_terminal(self) -> bool {
        self.0 >= Self::ALWAYS_FALSE.0
    }
}

impl ConstraintId for ScopedNarrowingConstraint {
    const EMPTY: Self = ALWAYS_TRUE;
}

impl Idx for ScopedNarrowingConstraint {
    fn new(value: usize) -> Self {
        assert!(value < Self::ALWAYS_FALSE.0 as usize);
        #[expect(clippy::cast_possible_truncation)]
        Self(value as u32)
    }

    fn index(self) -> usize {
        debug_assert!(!self.is_terminal());
        self.0 as usize
    }
}

const ALWAYS_TRUE: ScopedNarrowingConstraint = ScopedNarrowingConstraint::ALWAYS_TRUE;
const ALWAYS_FALSE: ScopedNarrowingConstraint = ScopedNarrowingConstraint::ALWAYS_FALSE;

/// Once a scope reaches this limit, approximate uncached combinations to avoid exponential
/// growth on pathological input.
const MAX_INTERIOR_NODES: usize = 512 * 1024;

/// basedpython: the copy [`NarrowingConstraintsBuilder::value_readings`] is making
struct ValueReadingCopy {
    restricted: FxHashMap<ScopedNarrowingConstraint, ScopedNarrowingConstraint>,
    joined: FxHashMap<
        (ScopedNarrowingConstraint, ScopedNarrowingConstraint),
        ScopedNarrowingConstraint,
    >,
    /// the arena size the copy stops at. the copy grows by at most [`MAX_INTERIOR_NODES`] of its
    /// own, as the formulas it copies may already have filled the arena
    limit: usize,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, get_size2::GetSize)]
pub struct InteriorNode {
    /// The predicate tested by this node.
    pub atom: ScopedPredicateId,
    /// The remaining formula when the predicate is true.
    pub if_true: ScopedNarrowingConstraint,
    /// The part of the formula that applies regardless of the predicate.
    pub if_uncertain: ScopedNarrowingConstraint,
    /// The remaining formula when the predicate is false.
    pub if_false: ScopedNarrowingConstraint,
}

#[derive(Debug, PartialEq, Eq, get_size2::GetSize)]
pub struct NarrowingConstraints {
    used_interiors: Box<[InteriorNode]>,
    used_indices: Option<RankBitBox>,
    /// basedpython: for each used node, the formula it is when every boolean operation is read as
    /// a value, with each reading atom false, `None` where the scope has no reading atom
    value_readings: Option<Box<[ScopedNarrowingConstraint]>>,
}

impl NarrowingConstraints {
    /// Creates a constraint graph from compacted interior nodes for use by downstream tests.
    ///
    /// The nodes must satisfy the same ordering and allocation invariants as graphs produced by
    /// [`NarrowingConstraintsBuilder`].
    pub fn from_test_nodes(nodes: Vec<InteriorNode>) -> Self {
        Self {
            used_interiors: nodes.into_boxed_slice(),
            used_indices: None,
            value_readings: None,
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.used_interiors.is_empty()
    }

    pub fn get_interior_node(&self, id: ScopedNarrowingConstraint) -> &InteriorNode {
        &self.used_interiors[self.used_index(id)]
    }

    fn used_index(&self, id: ScopedNarrowingConstraint) -> usize {
        debug_assert!(!id.is_terminal());
        let raw_index = id.0 as usize;
        if let Some(used_indices) = &self.used_indices {
            debug_assert!(
                used_indices.get_bit(raw_index).unwrap_or(false),
                "all used narrowing constraints should have been marked as used",
            );
            used_indices.rank(raw_index) as usize
        } else {
            raw_index
        }
    }

    /// basedpython: `id` where every boolean operation is read as a value, `None` where no
    /// formula holds a reading atom. a projection never has to take a reading atom out of it,
    /// which joins the branches either side of the atom at every node it sits on
    pub fn value_reading(
        &self,
        id: ScopedNarrowingConstraint,
    ) -> Option<ScopedNarrowingConstraint> {
        let value_readings = self.value_readings.as_ref()?;
        Some(if id.is_terminal() {
            id
        } else {
            value_readings[self.used_index(id)]
        })
    }
}

#[derive(Debug, Default)]
pub struct NarrowingConstraintsBuilder {
    interiors: InternedNodes<ScopedNarrowingConstraint, InteriorNode>,
    and_cache: BinaryConstraintCache<ScopedNarrowingConstraint>,
    or_cache: BinaryConstraintCache<ScopedNarrowingConstraint>,
    /// basedpython: where the reading atoms are ordered, as a reachability diagram orders them,
    /// so a reachability gate converts to a narrowing gate node for node
    reader_atoms: ReaderAtoms,
}

impl NarrowingConstraintsBuilder {
    /// basedpython: see [`ReaderAtoms::open`]
    pub(crate) fn open_reader_atom(&mut self, atom: ScopedPredicateId) {
        self.reader_atoms.open(atom);
    }

    /// basedpython: see [`ReaderAtoms::close`]
    pub(crate) fn close_reader_atom(&mut self, atom: ScopedPredicateId, next: ScopedPredicateId) {
        self.reader_atoms.close(atom, next);
    }

    /// Whether uncached combinations may lose precision at the arena limit.
    pub(crate) fn is_saturated(&self) -> bool {
        self.interiors.len() >= MAX_INTERIOR_NODES
    }

    pub(crate) fn build(mut self) -> NarrowingConstraints {
        let value_readings = self.value_readings();
        let (used_interiors, used_indices) = self.interiors.into_used_nodes();
        NarrowingConstraints {
            used_interiors,
            used_indices,
            value_readings,
        }
    }

    /// basedpython: [`NarrowingConstraints::value_reading`] of every used node, in id order once
    /// the formulas it adds are marked used too
    fn value_readings(&mut self) -> Option<Box<[ScopedNarrowingConstraint]>> {
        if self.reader_atoms.is_empty() {
            return None;
        }
        let used = (0..self.interiors.len())
            .map(ScopedNarrowingConstraint::new)
            .filter(|&id| self.interiors.is_used(id))
            .collect::<Vec<_>>();
        let mut copy = ValueReadingCopy {
            restricted: FxHashMap::default(),
            joined: FxHashMap::default(),
            limit: self.interiors.len() + MAX_INTERIOR_NODES,
        };
        let mut changed = false;
        for &id in &used {
            let value_reading = self.without_readings(id, &mut copy);
            changed |= value_reading != id;
            self.mark_used(value_reading);
        }
        if !changed {
            return None;
        }
        Some(
            (0..self.interiors.len())
                .map(ScopedNarrowingConstraint::new)
                .filter(|&id| self.interiors.is_used(id))
                .map(|id| copy.restricted.get(&id).copied().unwrap_or(id))
                .collect(),
        )
    }

    /// basedpython: `root` with every reading atom false. a node `if_uncertain or (R and if_true)
    /// or (not R and if_false)` on a reading atom `R` is `if_uncertain or if_false`
    ///
    /// the two edges are joined node by node, as a projection joins them ([`Self::join`]), and
    /// not through [`Self::add_interior`]: its absorption moves a branch onto `if_uncertain`, past
    /// the predicates that would have ruled the branch out where they are uninhabited
    ///
    /// a node the copy has no room for is kept with its reading atom, which a projection reading
    /// every operation as a value takes as false itself
    fn without_readings(
        &mut self,
        root: ScopedNarrowingConstraint,
        copy: &mut ValueReadingCopy,
    ) -> ScopedNarrowingConstraint {
        let get = |restricted: &FxHashMap<_, _>, id: ScopedNarrowingConstraint| {
            if id.is_terminal() {
                Some(id)
            } else {
                restricted.get(&id).copied()
            }
        };
        let mut pending = vec![root];
        while let Some(&id) = pending.last() {
            if get(&copy.restricted, id).is_some() {
                pending.pop();
                continue;
            }
            let node = self.interiors[id];
            let children = [node.if_true, node.if_uncertain, node.if_false];
            let unvisited = children
                .into_iter()
                .filter(|&child| get(&copy.restricted, child).is_none())
                .collect::<Vec<_>>();
            if !unvisited.is_empty() {
                pending.extend(unvisited);
                continue;
            }
            pending.pop();
            let [if_true, if_uncertain, if_false] =
                children.map(|child| get(&copy.restricted, child).unwrap_or(child));
            let result = if self.reader_atoms.contains(node.atom) {
                self.join(if_uncertain, if_false, copy)
            } else if [if_true, if_uncertain, if_false] == children {
                Some(id)
            } else {
                self.intern_without_absorbing(
                    InteriorNode {
                        atom: node.atom,
                        if_true,
                        if_uncertain,
                        if_false,
                    },
                    copy.limit,
                )
            };
            copy.restricted.insert(id, result.unwrap_or(id));
        }
        get(&copy.restricted, root).unwrap_or(root)
    }

    /// basedpython: `a or b`, merging the two diagrams node by node as a projection joins them
    fn join(
        &mut self,
        a: ScopedNarrowingConstraint,
        b: ScopedNarrowingConstraint,
        copy: &mut ValueReadingCopy,
    ) -> Option<ScopedNarrowingConstraint> {
        match (a, b) {
            (ALWAYS_TRUE, _) | (_, ALWAYS_TRUE) => return Some(ALWAYS_TRUE),
            (ALWAYS_FALSE, other) | (other, ALWAYS_FALSE) => return Some(other),
            _ if a == b => return Some(a),
            _ => {}
        }
        let key = if b.0 < a.0 { (b, a) } else { (a, b) };
        if let Some(&cached) = copy.joined.get(&key) {
            return Some(cached);
        }
        let (a_node, b_node) = (self.interiors[a], self.interiors[b]);
        let node = match self.cmp_atoms(a, b) {
            Ordering::Equal => InteriorNode {
                atom: a_node.atom,
                if_true: self.join(a_node.if_true, b_node.if_true, copy)?,
                if_uncertain: self.join(a_node.if_uncertain, b_node.if_uncertain, copy)?,
                if_false: self.join(a_node.if_false, b_node.if_false, copy)?,
            },
            Ordering::Less => InteriorNode {
                if_uncertain: self.join(a_node.if_uncertain, b, copy)?,
                ..a_node
            },
            Ordering::Greater => InteriorNode {
                if_uncertain: self.join(a, b_node.if_uncertain, copy)?,
                ..b_node
            },
        };
        let result = self.intern_without_absorbing(node, copy.limit)?;
        copy.joined.insert(key, result);
        Some(result)
    }

    /// basedpython: `node` with only the reductions every reading of a diagram agrees on, `None`
    /// where the arena has reached `limit`
    fn intern_without_absorbing(
        &mut self,
        node: InteriorNode,
        limit: usize,
    ) -> Option<ScopedNarrowingConstraint> {
        if node.if_uncertain == ALWAYS_TRUE {
            return Some(ALWAYS_TRUE);
        }
        if node.if_true == node.if_false && node.if_true == node.if_uncertain {
            return Some(node.if_true);
        }
        if let Some(cached) = self.interiors.find(&node) {
            return Some(cached);
        }
        if self.interiors.len() >= limit {
            return None;
        }
        Some(self.interiors.intern(node))
    }

    pub(crate) fn mark_used(&mut self, node: ScopedNarrowingConstraint) {
        if !node.is_terminal() && self.interiors.mark_used(node) {
            let node = self.interiors[node];
            self.mark_used(node.if_true);
            self.mark_used(node.if_uncertain);
            self.mark_used(node.if_false);
        }
    }

    fn cmp_atoms(&self, a: ScopedNarrowingConstraint, b: ScopedNarrowingConstraint) -> Ordering {
        if a == b || (a.is_terminal() && b.is_terminal()) {
            Ordering::Equal
        } else if a.is_terminal() {
            Ordering::Greater
        } else if b.is_terminal() {
            Ordering::Less
        } else {
            let (a, b) = (self.interiors[a].atom, self.interiors[b].atom);
            self.reader_atoms
                .rank(a)
                .cmp(&self.reader_atoms.rank(b))
                .reverse()
        }
    }

    fn add_interior(&mut self, node: InteriorNode) -> ScopedNarrowingConstraint {
        if node.if_uncertain == ALWAYS_TRUE {
            return ALWAYS_TRUE;
        }
        if node.if_true == node.if_false && node.if_true == node.if_uncertain {
            return node.if_true;
        }

        // Find and absorb cofactors if we can. (See module documentation for more details.)
        // `if_uncertain` contributes to both cofactors. If either cofactor is already true,
        // then the remaining cofactor can be lifted into `if_uncertain`, avoiding shapes like
        // `A or (not A and B)`.
        let when_true = self.add_or_constraint(node.if_true, node.if_uncertain);
        let when_false = self.add_or_constraint(node.if_false, node.if_uncertain);
        if when_true == when_false {
            return when_true;
        }
        if when_true == ALWAYS_TRUE
            && !(node.if_true == ALWAYS_TRUE && node.if_false == ALWAYS_FALSE)
        {
            return self.add_interior(InteriorNode {
                atom: node.atom,
                if_true: ALWAYS_TRUE,
                if_uncertain: when_false,
                if_false: ALWAYS_FALSE,
            });
        }
        if when_false == ALWAYS_TRUE
            && !(node.if_true == ALWAYS_FALSE && node.if_false == ALWAYS_TRUE)
        {
            return self.add_interior(InteriorNode {
                atom: node.atom,
                if_true: ALWAYS_FALSE,
                if_uncertain: when_true,
                if_false: ALWAYS_TRUE,
            });
        }

        self.interiors.intern(node)
    }

    pub(crate) fn add_atom(&mut self, predicate: ScopedPredicateId) -> ScopedNarrowingConstraint {
        if predicate == ScopedPredicateId::ALWAYS_FALSE {
            ALWAYS_FALSE
        } else if predicate == ScopedPredicateId::ALWAYS_TRUE {
            ALWAYS_TRUE
        } else {
            self.add_interior(InteriorNode {
                atom: predicate,
                if_true: ALWAYS_TRUE,
                if_uncertain: ALWAYS_FALSE,
                if_false: ALWAYS_FALSE,
            })
        }
    }

    pub(crate) fn add_negated_atom(
        &mut self,
        predicate: ScopedPredicateId,
    ) -> ScopedNarrowingConstraint {
        if predicate == ScopedPredicateId::ALWAYS_FALSE {
            ALWAYS_TRUE
        } else if predicate == ScopedPredicateId::ALWAYS_TRUE {
            ALWAYS_FALSE
        } else {
            self.add_interior(InteriorNode {
                atom: predicate,
                if_true: ALWAYS_FALSE,
                if_uncertain: ALWAYS_FALSE,
                if_false: ALWAYS_TRUE,
            })
        }
    }

    /// Adds a constraint that selects between two formulas based on `predicate`.
    pub(crate) fn add_conditional(
        &mut self,
        predicate: ScopedPredicateId,
        if_true: ScopedNarrowingConstraint,
        if_false: ScopedNarrowingConstraint,
    ) -> ScopedNarrowingConstraint {
        let node = InteriorNode {
            atom: predicate,
            if_true,
            if_uncertain: ALWAYS_FALSE,
            if_false,
        };
        debug_assert!(
            [if_true, if_false]
                .into_iter()
                .all(|child| child.is_terminal()
                    || self.reader_atoms.rank(self.interiors[child].atom)
                        < self.reader_atoms.rank(predicate)),
            "a conditional's atom must be ordered above its branches' atoms"
        );
        if let Some(cached) = self.interiors.find(&node) {
            return cached;
        }
        if self.is_saturated() {
            return ALWAYS_TRUE;
        }

        self.add_interior(node)
    }

    #[inline]
    pub(crate) fn add_or_constraint(
        &mut self,
        a: ScopedNarrowingConstraint,
        b: ScopedNarrowingConstraint,
    ) -> ScopedNarrowingConstraint {
        match (a, b) {
            (ALWAYS_TRUE, _) | (_, ALWAYS_TRUE) => return ALWAYS_TRUE,
            (ALWAYS_FALSE, other) | (other, ALWAYS_FALSE) => return other,
            _ if a == b => return a,
            _ => {}
        }

        let (a, b) = if b.0 < a.0 { (b, a) } else { (a, b) };
        if let Some(cached) = self.or_cache.get(a, b) {
            return cached;
        }
        self.or_uncached(a, b)
    }

    /// Compute the disjunction of two interior nodes in ascending ID order after a cache miss.
    fn or_uncached(
        &mut self,
        a: ScopedNarrowingConstraint,
        b: ScopedNarrowingConstraint,
    ) -> ScopedNarrowingConstraint {
        if self.is_saturated() {
            return ALWAYS_TRUE;
        }

        // See the "BDDs with lazy unions (or ternary decision diagrams)" section for the edge
        // calculations below:
        // https://elixir-lang.org/blog/2025/12/02/lazier-bdds-for-set-theoretic-types/#bdds-with-lazy-unions-or-ternary-decision-diagrams
        let result = match self.cmp_atoms(a, b) {
            Ordering::Equal => {
                let a_node = self.interiors[a];
                let b_node = self.interiors[b];
                let if_true = self.add_or_constraint(a_node.if_true, b_node.if_true);
                let if_uncertain = self.add_or_constraint(a_node.if_uncertain, b_node.if_uncertain);
                let if_false = self.add_or_constraint(a_node.if_false, b_node.if_false);
                self.add_interior(InteriorNode {
                    atom: a_node.atom,
                    if_true,
                    if_uncertain,
                    if_false,
                })
            }
            ordering @ (Ordering::Less | Ordering::Greater) => {
                let (node, other) = if ordering == Ordering::Less {
                    (self.interiors[a], b)
                } else {
                    (self.interiors[b], a)
                };
                let if_uncertain = self.add_or_constraint(node.if_uncertain, other);
                self.add_interior(InteriorNode {
                    atom: node.atom,
                    if_true: node.if_true,
                    if_uncertain,
                    if_false: node.if_false,
                })
            }
        };

        self.or_cache.insert(a, b, result);
        result
    }

    #[inline]
    pub(crate) fn add_and_constraint(
        &mut self,
        a: ScopedNarrowingConstraint,
        b: ScopedNarrowingConstraint,
    ) -> ScopedNarrowingConstraint {
        match (a, b) {
            (ALWAYS_FALSE, _) | (_, ALWAYS_FALSE) => return ALWAYS_FALSE,
            (ALWAYS_TRUE, other) | (other, ALWAYS_TRUE) => return other,
            _ if a == b => return a,
            _ => {}
        }

        let (a, b) = if b.0 < a.0 { (b, a) } else { (a, b) };
        if let Some(cached) = self.and_cache.get(a, b) {
            return cached;
        }
        self.and_uncached(a, b)
    }

    /// Compute the conjunction of two interior nodes in ascending ID order after a cache miss.
    fn and_uncached(
        &mut self,
        a: ScopedNarrowingConstraint,
        b: ScopedNarrowingConstraint,
    ) -> ScopedNarrowingConstraint {
        if self.is_saturated() {
            // A conjunction implies either operand. Keep the more recently interned one
            // so a new check can still narrow a binding after a complex merge.
            return b;
        }

        // See the "Lazier BDDs (for intersections)" section for the edge calculations below:
        // https://elixir-lang.org/blog/2025/12/02/lazier-bdds-for-set-theoretic-types/#lazier-bdds-for-intersections
        let result = match self.cmp_atoms(a, b) {
            Ordering::Equal => {
                let a_node = self.interiors[a];
                let b_node = self.interiors[b];

                let b_true_or_uncertain =
                    self.add_or_constraint(b_node.if_true, b_node.if_uncertain);
                let true_from_a = self.add_and_constraint(a_node.if_true, b_true_or_uncertain);
                let true_from_uncertain =
                    self.add_and_constraint(a_node.if_uncertain, b_node.if_true);
                let if_true = self.add_or_constraint(true_from_a, true_from_uncertain);

                let if_uncertain =
                    self.add_and_constraint(a_node.if_uncertain, b_node.if_uncertain);

                let b_false_or_uncertain =
                    self.add_or_constraint(b_node.if_false, b_node.if_uncertain);
                let false_from_a = self.add_and_constraint(a_node.if_false, b_false_or_uncertain);
                let false_from_uncertain =
                    self.add_and_constraint(a_node.if_uncertain, b_node.if_false);
                let if_false = self.add_or_constraint(false_from_a, false_from_uncertain);

                self.add_interior(InteriorNode {
                    atom: a_node.atom,
                    if_true,
                    if_uncertain,
                    if_false,
                })
            }
            ordering @ (Ordering::Less | Ordering::Greater) => {
                let (node, other) = if ordering == Ordering::Less {
                    (self.interiors[a], b)
                } else {
                    (self.interiors[b], a)
                };
                let if_true = self.add_and_constraint(node.if_true, other);
                let if_uncertain = self.add_and_constraint(node.if_uncertain, other);
                let if_false = self.add_and_constraint(node.if_false, other);
                self.add_interior(InteriorNode {
                    atom: node.atom,
                    if_true,
                    if_uncertain,
                    if_false,
                })
            }
        };

        self.and_cache.insert(a, b, result);
        result
    }
}

impl DecisionDiagram for NarrowingConstraintsBuilder {
    type Id = ScopedNarrowingConstraint;

    fn decision(&self, id: Self::Id) -> Option<(ScopedPredicateId, [Self::Id; 3])> {
        (!id.is_terminal()).then(|| {
            let node = self.interiors[id];
            (node.atom, [node.if_true, node.if_uncertain, node.if_false])
        })
    }

    fn is_ordered_below(&self, atom: ScopedPredicateId, predicate: ScopedPredicateId) -> bool {
        self.reader_atoms.rank(atom) < self.reader_atoms.rank(predicate)
    }

    fn select(&mut self, id: Self::Id, value: bool) -> Self::Id {
        let node = self.interiors[id];
        // The unconditional alternative applies for either value of the predicate.
        let selected = if value { node.if_true } else { node.if_false };
        self.add_or_constraint(selected, node.if_uncertain)
    }

    fn rebuild(
        &mut self,
        atom: ScopedPredicateId,
        [if_true, if_uncertain, if_false]: [Self::Id; 3],
    ) -> Self::Id {
        if self.is_saturated() {
            return ALWAYS_TRUE;
        }
        self.add_interior(InteriorNode {
            atom,
            if_true,
            if_uncertain,
            if_false,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConstraintKey {
    NarrowingConstraint(ScopedNarrowingConstraint),
    NestedScope(FileScopeId),
    UseId(ScopedUseId),
    Snapshot(BindingsSnapshotId),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interned_nodes::ConstraintRestriction;

    fn predicate(index: usize) -> ScopedPredicateId {
        ScopedPredicateId::new(index)
    }

    fn evaluate(
        constraints: &NarrowingConstraintsBuilder,
        constraint: ScopedNarrowingConstraint,
        values: &[bool],
    ) -> bool {
        match constraint {
            ALWAYS_TRUE => true,
            ALWAYS_FALSE => false,
            _ => {
                let node = constraints.interiors[constraint];
                evaluate(constraints, node.if_uncertain, values)
                    || if values[node.atom.index()] {
                        evaluate(constraints, node.if_true, values)
                    } else {
                        evaluate(constraints, node.if_false, values)
                    }
            }
        }
    }

    /// `(R or not P) and Q`, a gate of the second operand of `p or ...` followed by a test of `q`,
    /// where `R` reads the operation as a type
    #[test]
    fn a_value_reading_takes_every_reading_atom_as_false() {
        let mut constraints = NarrowingConstraintsBuilder::default();
        let reading = predicate(1);
        constraints.open_reader_atom(reading);
        let not_p = constraints.add_negated_atom(predicate(0));
        constraints.close_reader_atom(reading, predicate(2));
        let read = constraints.add_atom(reading);
        let gate = constraints.add_or_constraint(read, not_p);
        let q = constraints.add_atom(predicate(2));
        let formula = constraints.add_and_constraint(gate, q);

        let value_reading = constraints.without_readings(
            formula,
            &mut ValueReadingCopy {
                restricted: FxHashMap::default(),
                joined: FxHashMap::default(),
                limit: MAX_INTERIOR_NODES,
            },
        );

        let mut pending = vec![value_reading];
        while let Some(id) = pending.pop() {
            if id.is_terminal() {
                continue;
            }
            let node = constraints.interiors[id];
            assert_ne!(node.atom, reading);
            pending.extend([node.if_true, node.if_uncertain, node.if_false]);
        }
        for p in [false, true] {
            for q in [false, true] {
                assert_eq!(
                    evaluate(&constraints, value_reading, &[p, false, q]),
                    evaluate(&constraints, formula, &[p, false, q]),
                );
            }
        }
    }

    #[test]
    fn conjunction_keeps_new_checks_at_the_node_limit() {
        let mut constraints = NarrowingConstraintsBuilder::default();
        let earlier = constraints.add_atom(predicate(0));
        for i in 1..MAX_INTERIOR_NODES {
            constraints.add_atom(predicate(i));
        }
        let check = constraints.add_negated_atom(predicate(MAX_INTERIOR_NODES));
        assert_eq!(constraints.add_and_constraint(earlier, check), check);
        assert_eq!(constraints.add_and_constraint(check, earlier), check);
    }

    #[test]
    fn boolean_operations_match_their_truth_tables() {
        let mut constraints = NarrowingConstraintsBuilder::default();
        let a = constraints.add_atom(predicate(0));
        let b = constraints.add_atom(predicate(1));

        let a_or_b = constraints.add_or_constraint(a, b);
        let not_c = constraints.add_negated_atom(predicate(2));
        let formula = constraints.add_and_constraint(a_or_b, not_c);

        for mask in 0_u8..8 {
            let values = [mask & 0b001 != 0, mask & 0b010 != 0, mask & 0b100 != 0];
            assert_eq!(
                evaluate(&constraints, formula, &values),
                (values[0] || values[1]) && !values[2],
            );
        }
    }

    #[test]
    fn restriction_keeps_the_unconditional_alternative() {
        let mut constraints = NarrowingConstraintsBuilder::default();
        let [a, b, c] = [0, 1, 2].map(|i| constraints.add_atom(predicate(i)));
        let a_or_b = constraints.add_or_constraint(a, b);
        let formula = constraints.add_and_constraint(a_or_b, c);
        let a_and_c = constraints.add_and_constraint(a, c);

        for (value, expected) in [(true, c), (false, a_and_c)] {
            let mut restriction = ConstraintRestriction::new(predicate(1), value);
            assert_eq!(restriction.apply(&mut constraints, formula), expected);
        }
    }

    #[test]
    fn union_parks_the_other_operand_in_the_uncertain_branch() {
        let mut constraints = NarrowingConstraintsBuilder::default();
        let a = constraints.add_atom(predicate(0));
        let b = constraints.add_atom(predicate(1));

        let union = constraints.add_or_constraint(a, b);
        let root = constraints.interiors[union];

        assert_eq!(root.atom, predicate(1));
        assert_eq!(root.if_true, ALWAYS_TRUE);
        assert_eq!(root.if_uncertain, a);
        assert_eq!(root.if_false, ALWAYS_FALSE);
    }

    #[test]
    fn absorption_drops_failed_check_when_preceding_branch_reaches_merge() {
        let mut constraints = NarrowingConstraintsBuilder::default();
        let a = constraints.add_atom(predicate(0));
        let b = constraints.add_atom(predicate(1));
        let not_a = constraints.add_negated_atom(predicate(0));
        let later_branch = constraints.add_and_constraint(not_a, b);

        let merged = constraints.add_or_constraint(a, later_branch);
        let root = constraints.interiors[merged];

        assert_eq!(root.atom, predicate(1));
        assert_eq!(root.if_true, ALWAYS_TRUE);
        assert_eq!(root.if_uncertain, a);
        assert_eq!(root.if_false, ALWAYS_FALSE);

        for mask in 0_u8..4 {
            let values = [mask & 0b01 != 0, mask & 0b10 != 0];
            assert_eq!(
                evaluate(&constraints, merged, &values),
                values[0] || values[1]
            );
        }
    }

    #[test]
    fn absorption_keeps_common_failed_check_from_terminal_branch() {
        let mut constraints = NarrowingConstraintsBuilder::default();
        let not_a = constraints.add_negated_atom(predicate(0));
        let b = constraints.add_atom(predicate(1));
        let not_b = constraints.add_negated_atom(predicate(1));
        let c = constraints.add_atom(predicate(2));

        let b_branch = constraints.add_and_constraint(not_a, b);
        let c_branch = constraints.add_and_constraint(not_a, not_b);
        let c_branch = constraints.add_and_constraint(c_branch, c);
        let merged = constraints.add_or_constraint(b_branch, c_branch);

        for mask in 0_u8..8 {
            let values = [mask & 0b001 != 0, mask & 0b010 != 0, mask & 0b100 != 0];
            assert_eq!(
                evaluate(&constraints, merged, &values),
                !values[0] && (values[1] || values[2]),
            );
        }
    }
}
