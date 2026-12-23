//! basedpython: tuples that hold several runs of unknown length, in order.
//!
//! Joining two tuples of unknown length keeps both runs where they stand:
//!
//! ```by
//! def concat(xs: (*: int), ys: (*: str)):
//!     reveal_type(xs + ys)  # revealed: (*: int, *: str)
//! ```
//!
//! What lies between the outermost runs has no position known from either end, so together the runs
//! and the elements between them are the tuple's one [`VariableSegment`], and the elements around
//! them stay its prefix and suffix.

use itertools::Itertools;
use rustc_hash::FxHashMap;

use crate::types::RecursiveTypeNormalizer;
use crate::types::constraints::ConstraintSet;
use crate::types::relation::TypeRelationChecker;
use crate::types::tuple::{
    Tuple, TupleSpec, TupleSpecBuilder, VariableLengthTuple, VariableSegment,
};
use crate::types::{BoundTypeVarInstance, Type, UnionBuilder};
use crate::{Db, ProgramEnvironment};

/// One part of a tuple's contents.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub enum TuplePart<'db> {
    /// Exactly one element.
    Element(Type<'db>),
    /// Any number of elements. Never a [`VariableSegment::Several`], whose parts stand for it.
    Run(VariableSegment<'db>),
}

/// Two or more runs, with the elements that stand between them.
///
/// The first part and the last are runs: an element outside them has a position known from an end
/// of the tuple. Construct one through [`TupleSpec::from_parts`], which keeps to that.
#[salsa::interned(debug, heap_size=ruff_memory_usage::heap_size)]
pub struct SeveralRuns<'db> {
    #[returns(deref)]
    pub(crate) parts: Box<[TuplePart<'db>]>,

    /// The union of the element types, which is what iterating the segment produces.
    #[returns(copy)]
    pub(crate) element_type: Type<'db>,

    /// The union of what each part gives the `tuple` class's type parameter, see
    /// [`VariableSegment::tuple_class_type`].
    #[returns(copy)]
    pub(crate) class_type: Type<'db>,
}

// The Salsa heap is tracked separately.
impl get_size2::GetSize for SeveralRuns<'_> {}

impl<'db> TuplePart<'db> {
    fn element_type(self, db: &'db dyn Db) -> Type<'db> {
        match self {
            Self::Element(element) => element,
            Self::Run(run) => run.element_type(db),
        }
    }

    fn tuple_class_type(self, db: &'db dyn Db) -> Type<'db> {
        match self {
            Self::Element(element) => element,
            Self::Run(run) => run.tuple_class_type(db),
        }
    }
}

impl<'db> VariableSegment<'db> {
    /// The runs of this segment and the elements between them, in order.
    fn parts(self, db: &'db dyn Db) -> Vec<TuplePart<'db>> {
        match self {
            Self::Several(several) => several.parts(db).to_vec(),
            run => vec![TuplePart::Run(run)],
        }
    }

    /// The segment made of `parts`, which hold two runs or more and start and end with one.
    fn several(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        parts: &[TuplePart<'db>],
        cycle_recovery: bool,
    ) -> Self {
        let union = |element: fn(TuplePart<'db>, &'db dyn Db) -> Type<'db>| {
            let mut builder = UnionBuilder::new(db, env)
                .unpack_aliases(false)
                .cycle_recovery(cycle_recovery);
            for part in parts {
                builder.add_in_place(element(*part, db));
            }
            builder.build()
        };
        Self::Several(SeveralRuns::new(
            db,
            Box::<[TuplePart<'db>]>::from(parts),
            union(TuplePart::element_type),
            union(TuplePart::tuple_class_type),
        ))
    }

    /// The type variable tuples this segment unpacks.
    pub(crate) fn typevartuples(
        self,
        db: &'db dyn Db,
    ) -> impl Iterator<Item = BoundTypeVarInstance<'db>> {
        self.parts(db).into_iter().filter_map(|part| match part {
            TuplePart::Run(run) => run.typevartuple(),
            TuplePart::Element(_) => None,
        })
    }
}

impl<'db> SeveralRuns<'db> {
    /// The same runs in reverse order.
    pub(super) fn reversed(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> VariableSegment<'db> {
        let parts: Vec<_> = self
            .parts(db)
            .iter()
            .rev()
            .map(|part| match part {
                TuplePart::Element(element) => TuplePart::Element(*element),
                TuplePart::Run(run) => TuplePart::Run(run.reversed(db, env)),
            })
            .collect();
        VariableSegment::several(db, env, &parts, false)
    }

    pub(super) fn normalize_recursive(
        self,
        db: &'db dyn Db,
        normalizer: &mut RecursiveTypeNormalizer<'_, 'db>,
        nested: bool,
    ) -> Option<VariableSegment<'db>> {
        let parts = self
            .parts(db)
            .iter()
            .map(|part| {
                Some(match part {
                    TuplePart::Element(element) => {
                        TuplePart::Element(normalizer.normalize_argument(db, *element, nested)?)
                    }
                    TuplePart::Run(run) => {
                        TuplePart::Run(run.normalize_recursive(db, normalizer, nested)?)
                    }
                })
            })
            .collect::<Option<Vec<_>>>()?;
        Some(VariableSegment::several(db, normalizer.env, &parts, true))
    }
}

impl<'db> TupleSpec<'db> {
    /// The contents of this tuple in order.
    pub(crate) fn parts(&self, db: &'db dyn Db) -> Vec<TuplePart<'db>> {
        match self {
            Tuple::Fixed(tuple) => tuple.iter_all_elements().map(TuplePart::Element).collect(),
            Tuple::Variable(tuple) => tuple.parts(db),
        }
    }

    /// How many runs and elements stand from the first run to the last.
    pub(crate) fn run_part_count(&self, db: &'db dyn Db) -> usize {
        match self {
            Tuple::Fixed(_) => 0,
            Tuple::Variable(tuple) => match tuple.variable() {
                VariableSegment::Several(several) => several.parts(db).len(),
                _ => 1,
            },
        }
    }

    /// The type variable tuples that share this tuple with another run.
    pub(crate) fn several_run_packs(&self, db: &'db dyn Db) -> Vec<BoundTypeVarInstance<'db>> {
        match self {
            Tuple::Variable(tuple) if self.holds_several_runs() => {
                tuple.variable().typevartuples(db).collect()
            }
            _ => Vec::new(),
        }
    }

    /// What each of two packs with fixed elements between them holds of `elements`, where only one
    /// split puts elements that fit between the packs: `(*A, bytes, *B)` of `(int, bytes, str)`.
    ///
    /// `None` where this tuple is of another shape, or more than one split fits, or none does.
    pub(crate) fn split_between_packs<'a>(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        elements: &'a [Type<'db>],
    ) -> Option<[(BoundTypeVarInstance<'db>, &'a [Type<'db>]); 2]> {
        let Tuple::Variable(tuple) = self else {
            return None;
        };
        let VariableSegment::Several(several) = tuple.variable() else {
            return None;
        };
        let [
            TuplePart::Run(VariableSegment::TypeVarTuple(first)),
            between @ ..,
            TuplePart::Run(VariableSegment::TypeVarTuple(last)),
        ] = several.parts(db)
        else {
            return None;
        };
        let between = between
            .iter()
            .map(|part| match part {
                TuplePart::Element(element) => Some(*element),
                TuplePart::Run(_) => None,
            })
            .collect::<Option<Vec<_>>>()?;
        if between.is_empty() {
            return None;
        }
        let start = elements
            .windows(between.len())
            .positions(|window| {
                window
                    .iter()
                    .zip(&between)
                    .all(|(element, expected)| element.is_assignable_to(db, env, *expected))
            })
            .exactly_one()
            .ok()?;
        Some([
            (*first, &elements[..start]),
            (*last, &elements[start + between.len()..]),
        ])
    }

    /// The tuple whose contents are `parts` in order.
    ///
    /// A run that adds nothing to the next one is left out: `(*: int, *: int)` has the values of
    /// `(*: int)`, and `(*: int, int, *: int)` those of `(int, *: int)`.
    pub(crate) fn from_parts(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        parts: impl IntoIterator<Item = TuplePart<'db>>,
    ) -> Self {
        let mut kept: Vec<TuplePart<'db>> = Vec::new();
        let mut last_run: Option<usize> = None;
        for part in parts {
            if let TuplePart::Run(run) = part {
                if let Some(index) = last_run
                    && kept[index] == part
                    && run.absorbs(db, &kept[index + 1..])
                {
                    kept.remove(index);
                }
                last_run = Some(kept.len());
            }
            kept.push(part);
        }

        // an element that a run before it repeats is written before that run, so that a tuple of
        // several runs has one spelling: `(*: int, int, *: str)` is `(int, *: int, *: str)`
        if kept
            .iter()
            .filter(|part| matches!(part, TuplePart::Run(_)))
            .count()
            > 1
        {
            for index in 1..kept.len() {
                if let TuplePart::Run(run) = kept[index - 1]
                    && run.typevartuple().is_none()
                    && run != VariableSegment::Bottom
                    && run.unit_len(db) == 1
                    && kept[index] == TuplePart::Element(run.unit_element(db, 0))
                {
                    kept.swap(index - 1, index);
                }
            }
        }

        let is_run = |part: &TuplePart<'db>| matches!(part, TuplePart::Run(_));
        let element = |part: &TuplePart<'db>| match part {
            TuplePart::Element(element) => Some(*element),
            TuplePart::Run(_) => None,
        };
        let Some((first, last)) = kept
            .iter()
            .position(is_run)
            .zip(kept.iter().rposition(is_run))
        else {
            return Tuple::heterogeneous(kept.iter().filter_map(element));
        };
        let segment = match &kept[first..=last] {
            [TuplePart::Run(run)] => *run,
            several => VariableSegment::several(db, env, several, false),
        };
        VariableLengthTuple::mixed(
            kept[..first].iter().filter_map(element),
            segment,
            kept[last + 1..].iter().filter_map(element),
        )
    }
}

impl<'db> VariableSegment<'db> {
    /// Whether this run, `between` and this run again are together `between` followed by the run,
    /// which holds where `between` is a whole number of the run's repetitions. A symbolic pack is
    /// not a repetition of anything.
    fn absorbs(self, db: &'db dyn Db, between: &[TuplePart<'db>]) -> bool {
        self.typevartuple().is_none()
            && between.len().is_multiple_of(self.unit_len(db))
            && between
                .iter()
                .enumerate()
                .all(|(index, part)| *part == TuplePart::Element(self.unit_element(db, index)))
    }
}

impl<'db> VariableLengthTuple<Type<'db>, VariableSegment<'db>> {
    /// The contents of this tuple in order.
    fn parts(&self, db: &'db dyn Db) -> Vec<TuplePart<'db>> {
        self.iter_prefix_elements()
            .map(TuplePart::Element)
            .chain(self.variable().parts(db))
            .chain(self.iter_suffix_elements().map(TuplePart::Element))
            .collect()
    }
}

impl<'db> TupleSpecBuilder<'db> {
    /// Concatenates another tuple to the end of this one, keeping every run where it stands.
    pub(crate) fn concat_in_order(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        other: &TupleSpec<'db>,
    ) -> Self {
        let parts = self.build().parts(db).into_iter().chain(other.parts(db));
        Self::from(&TupleSpec::from_parts(db, env, parts))
    }
}

/// How many elements a run of the source supplies.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Lengths {
    /// The relation holds only if it does for every number of elements.
    Every,
    /// The number is a gradual choice, so one that fits is enough.
    Any,
}

/// A place in the contents of a tuple: the part it is at, and how far into the unit of a
/// [`VariableSegment::Repeated`] run. A run is at its start before and after each repetition.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct Position {
    part: usize,
    offset: usize,
}

impl Position {
    const START: Self = Self { part: 0, offset: 0 };

    fn next_part(self) -> Self {
        Self {
            part: self.part + 1,
            offset: 0,
        }
    }
}

/// Relates the contents of two tuples, at least one of which holds several runs.
///
/// Reading a tuple's contents as a regular language over element types, the source is below the
/// target where every sequence the source describes is one the target describes. The two are
/// walked together, each element of the source matched with a part of the target that takes it.
///
/// A position only moves forward but for a run, which may be walked again from where it stands, so
/// a walk that comes back to a pair of positions has gone round one run of each side. It has found
/// nothing new to check, which is what a run of [`Lengths::Every`] length asks, and nothing new
/// that fits, which is what a run of [`Lengths::Any`] length looks for.
struct RunsRelation<'a, 'b, 'c, 'db> {
    checker: &'a TypeRelationChecker<'b, 'c, 'db>,
    db: &'db dyn Db,
    source: Vec<TuplePart<'db>>,
    target: Vec<TuplePart<'db>>,
    /// the answers for the pairs a walk reached by moving on to another part of either side
    answers: FxHashMap<(Position, Position), ConstraintSet<'db, 'c>>,
    /// the pairs the walk is at now, since it last moved on to another part of either side
    walking: Vec<(Position, Position)>,
}

impl<'db, 'c> RunsRelation<'_, '_, 'c, 'db> {
    fn check(&mut self, source: Position, target: Position) -> ConstraintSet<'db, 'c> {
        let pair = (source, target);
        if self.walking.contains(&pair) {
            return match self.source.get(source.part) {
                Some(TuplePart::Run(run)) if self.lengths(*run) == Lengths::Any => {
                    self.checker.never()
                }
                _ => self.checker.always(),
            };
        }
        let is_new_part = self
            .walking
            .last()
            .is_none_or(|(last_source, last_target)| {
                last_source.part != source.part || last_target.part != target.part
            });
        if !is_new_part {
            self.walking.push(pair);
            let result = self.check_from(source, target);
            self.walking.pop();
            return result;
        }
        if let Some(answer) = self.answers.get(&pair) {
            return *answer;
        }
        let outer = std::mem::replace(&mut self.walking, vec![pair]);
        let result = self.check_from(source, target);
        self.walking = outer;
        self.answers.insert(pair, result);
        result
    }

    fn check_from(&mut self, source: Position, target: Position) -> ConstraintSet<'db, 'c> {
        let db = self.db;
        let Some(part) = self.source.get(source.part).copied() else {
            return self.checker.when(self.may_end(target));
        };
        match part {
            TuplePart::Element(element) => self.take(element, source.next_part(), target),
            TuplePart::Run(VariableSegment::TypeVarTuple(pack)) => {
                self.take_pack(pack, source.next_part(), target)
            }
            TuplePart::Run(run) => {
                let element = run.unit_element(db, source.offset);
                let after = Position {
                    part: source.part,
                    offset: (source.offset + 1) % run.unit_len(db),
                };
                // a repetition that was begun is finished
                if source.offset != 0 {
                    return self.take(element, after, target);
                }
                if run == VariableSegment::Bottom
                    && self.target.get(target.part) == Some(&TuplePart::Run(run))
                {
                    return self.check(source.next_part(), target.next_part());
                }
                let ended = self.check(source.next_part(), target);
                match self.lengths(run) {
                    Lengths::Every => {
                        if ended.is_trivially_never_satisfied() {
                            return ended;
                        }
                        let continued = self.take(element, after, target);
                        ended.and(db, self.checker.constraints, || continued)
                    }
                    Lengths::Any => {
                        let continued = self.take(element, after, target);
                        ended.or(db, self.checker.constraints, || continued)
                    }
                }
            }
        }
    }

    /// The source supplies one `element` and goes on from `source`.
    fn take(
        &mut self,
        element: Type<'db>,
        source: Position,
        target: Position,
    ) -> ConstraintSet<'db, 'c> {
        let db = self.db;
        let constraints = self.checker.constraints;
        let Some(part) = self.target.get(target.part).copied() else {
            return self.checker.never();
        };
        let (expected, after) = match part {
            TuplePart::Element(expected) => (expected, target.next_part()),
            TuplePart::Run(VariableSegment::TypeVarTuple(_) | VariableSegment::Bottom) => {
                return self.checker.never();
            }
            TuplePart::Run(run) => (
                run.unit_element(db, target.offset),
                Position {
                    part: target.part,
                    offset: (target.offset + 1) % run.unit_len(db),
                },
            ),
        };
        let fits = self.checker.check_type_pair(db, element, expected);
        let taken = if fits.is_trivially_never_satisfied() {
            fits
        } else {
            let rest = self.check(source, after);
            fits.and(db, constraints, || rest)
        };
        if !self.may_skip(target) {
            return taken;
        }
        let skipped = self.take(element, source, target.next_part());
        taken.or(db, constraints, || skipped)
    }

    /// The source supplies the elements of `pack` and goes on from `source`. Nothing is known of
    /// their number, so only the same pack holds them all, or a run that takes any element.
    fn take_pack(
        &mut self,
        pack: BoundTypeVarInstance<'db>,
        source: Position,
        target: Position,
    ) -> ConstraintSet<'db, 'c> {
        let db = self.db;
        let constraints = self.checker.constraints;
        let taken = match self.target.get(target.part).copied() {
            None | Some(TuplePart::Element(_)) => return self.checker.never(),
            Some(TuplePart::Run(VariableSegment::TypeVarTuple(expected))) => {
                return if pack.is_same_typevar_as(db, expected) {
                    self.check(source, target.next_part())
                } else {
                    self.checker.never()
                };
            }
            Some(TuplePart::Run(
                run @ (VariableSegment::Homogeneous(_) | VariableSegment::Exact(_)),
            )) => {
                let fits = self
                    .checker
                    .check_type_pair(db, Type::object(), run.element_type(db));
                let rest = self.check(source, target);
                fits.and(db, constraints, || rest)
            }
            Some(TuplePart::Run(_)) => self.checker.never(),
        };
        if !self.may_skip(target) {
            return taken;
        }
        let skipped = self.take_pack(pack, source, target.next_part());
        taken.or(db, constraints, || skipped)
    }

    /// Whether the part at `target` may supply no more elements.
    fn may_skip(&self, target: Position) -> bool {
        target.offset == 0
            && matches!(
                self.target.get(target.part),
                Some(TuplePart::Run(
                    VariableSegment::Homogeneous(_)
                        | VariableSegment::Exact(_)
                        | VariableSegment::Repeated(_)
                ))
            )
    }

    /// Whether the target may supply no more elements at all.
    fn may_end(&self, target: Position) -> bool {
        self.may_skip(target) && self.may_end(target.next_part())
            || target.part == self.target.len()
    }

    fn lengths(&self, run: VariableSegment<'db>) -> Lengths {
        if run == VariableSegment::Bottom
            || self.checker.relation.is_assignability()
                && run.has_gradual_length(self.db, self.checker.env)
        {
            Lengths::Any
        } else {
            Lengths::Every
        }
    }
}

impl<'c, 'db> TypeRelationChecker<'_, 'c, 'db> {
    /// Relates two tuples, at least one of which holds several runs, see [`RunsRelation`].
    ///
    /// A pack the relation is solving for is not solved here: `(*Ts, *Us)` splits a tuple in as
    /// many ways as it has elements, and none is better than another.
    pub(super) fn check_runs(
        &self,
        db: &'db dyn Db,
        source: &TupleSpec<'db>,
        target: &TupleSpec<'db>,
    ) -> ConstraintSet<'db, 'c> {
        // both subtyping and redundancy require the comparison to hold for the target's bottom
        // materialization
        let target = target
            .parts(db)
            .into_iter()
            .map(|part| match part {
                TuplePart::Run(run) => TuplePart::Run(self.tuple_target_segment(db, run)),
                element @ TuplePart::Element(_) => element,
            })
            .collect_vec();
        RunsRelation {
            checker: self,
            db,
            source: source.parts(db),
            target,
            answers: FxHashMap::default(),
            walking: Vec::new(),
        }
        .check(Position::START, Position::START)
    }
}
