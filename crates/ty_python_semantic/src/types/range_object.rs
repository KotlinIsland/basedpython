//! basedpython: a `range(...)` call's result, with what the call knew about each argument
//!
//! ```py
//! for i in range(3, 10):
//!     reveal_type(i)  # revealed: LiteralRange[3, 10]
//!
//! reveal_type(11 in range(11))  # revealed: Literal[False]
//! reveal_type(len(range(1, 10, 2)))  # revealed: Literal[5]
//! ```
//!
//! each of `start`, `stop` and `step` is an int set, the values the argument's type allows, or
//! unknown, which holds every value. a range object is one choice of the three, so the instance
//! stands for every range a choice of values from the sets gives, and what it says about
//! iteration, `in` and `len` holds for each of them

use std::slice;

use crate::types::int_range::{End, IntInterval};
use crate::types::{KnownInstanceType, Type, UnionType};
use crate::{Db, ProgramEnvironment};
use ty_python_core::Truthiness;

/// the largest length `len()` is given as a literal: past it, `len()` raises `OverflowError` on
/// a platform whose `sys.maxsize` is `2**31 - 1`
const LARGEST_LITERAL_LENGTH: i128 = (1 << 31) - 1;

/// a `range` object built from arguments whose types are known, built only through
/// [`RangeInstance::of_arguments`]
#[salsa::interned(debug, constructor=new_internal, heap_size=ruff_memory_usage::heap_size)]
pub struct RangeInstance<'db> {
    /// the int set of `start`, a union of unpromotable int literals and ranges sorted by value,
    /// or `None` when unknown
    #[returns(copy)]
    pub(crate) start: Option<Type<'db>>,
    /// the int set of `stop`, as `start`
    #[returns(copy)]
    pub(crate) stop: Option<Type<'db>>,
    /// the int set of `step`, as `start`. it never holds 0, since `range()` raises for it
    #[returns(copy)]
    pub(crate) step: Option<Type<'db>>,
}

// the salsa heap is tracked separately
impl get_size2::GetSize for RangeInstance<'_> {}

impl<'db> RangeInstance<'db> {
    /// the `range` object of a call whose arguments have these types, `None` standing for an
    /// argument whose values are unknown. a type is an argument's int set when it is made of int
    /// literals, bool literals (as their values) and ranges; any other type leaves the argument
    /// unknown. `step`'s 0 is left out, since no successful call has it
    ///
    /// an argument with no value (`Never`) makes the instance `Never`, as no call produced it
    pub(crate) fn of_arguments(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        start: Option<Type<'db>>,
        stop: Option<Type<'db>>,
        step: Option<Type<'db>>,
    ) -> Type<'db> {
        let Some(start) = ArgumentSet::of(db, start) else {
            return Type::Never;
        };
        let Some(stop) = ArgumentSet::of(db, stop) else {
            return Type::Never;
        };
        let Some(step) = ArgumentSet::of(db, step).and_then(ArgumentSet::without_zero) else {
            return Type::Never;
        };
        Type::KnownInstance(KnownInstanceType::Range(Self::new_internal(
            db,
            start.into_type(db, env),
            stop.into_type(db, env),
            step.into_type(db, env),
        )))
    }

    /// whether `ty` is the step a call cannot have: it holds 0 and nothing else
    pub(crate) fn is_zero_step(db: &'db dyn Db, ty: Type<'db>) -> bool {
        matches!(
            ArgumentSet::of(db, Some(ty)),
            Some(ArgumentSet::Known(intervals))
                if intervals.iter().all(|interval| *interval == IntInterval::single(0))
        )
    }

    fn arguments(self, db: &'db dyn Db) -> [ArgumentSet; 3] {
        [self.start(db), self.stop(db), self.step(db)]
            .map(|argument| ArgumentSet::of(db, argument).unwrap_or(ArgumentSet::Unknown))
    }

    fn shape(self, db: &'db dyn Db) -> Shape {
        let [start, stop, step] = self.arguments(db);
        let (positive, negative) = match &step {
            ArgumentSet::Unknown => (
                Some(Hull {
                    lower: End::Finite(1),
                    upper: End::PosInf,
                }),
                Some(Hull {
                    lower: End::NegInf,
                    upper: End::Finite(-1),
                }),
            ),
            ArgumentSet::Known(intervals) => {
                let positive = IntInterval::new(Some(1), None);
                let negative = IntInterval::new(None, Some(-1));
                let part = |side: Option<IntInterval>| {
                    let side = side?;
                    Hull::of(
                        intervals
                            .iter()
                            .filter_map(|interval| interval.intersection(side)),
                    )
                };
                (part(positive), part(negative))
            }
        };
        Shape {
            start: start.hull(),
            stop: stop.hull(),
            start_value: start.single_value(),
            step_value: step.single_value(),
            steps_are_units: step.is_known_within_units(),
            positive,
            negative,
        }
    }

    /// whether every range this instance stands for is non-empty (`AlwaysTrue`), or every one is
    /// empty (`AlwaysFalse`)
    pub(crate) fn non_emptiness(self, db: &'db dyn Db) -> Truthiness {
        let shape = self.shape(db);
        let (mut non_empty, mut empty) = (true, true);
        if shape.positive.is_some() {
            non_empty &= shape.start.upper < shape.stop.lower;
            empty &= shape.start.lower >= shape.stop.upper;
        }
        if shape.negative.is_some() {
            non_empty &= shape.start.lower > shape.stop.upper;
            empty &= shape.start.upper <= shape.stop.lower;
        }
        if non_empty {
            Truthiness::AlwaysTrue
        } else if empty {
            Truthiness::AlwaysFalse
        } else {
            Truthiness::Ambiguous
        }
    }

    /// the type of the values iterating any of the ranges can yield: the smallest range holding
    /// them, promotable as an int literal in a display is
    pub(crate) fn element_type(self, db: &'db dyn Db) -> Type<'db> {
        let shape = self.shape(db);
        let values = [shape.positive_values(), shape.negative_values()]
            .into_iter()
            .flatten()
            .reduce(Hull::hull);
        values.map_or(Type::Never, |values| values.to_type(db))
    }

    /// whether every value of `element` lies in every range (`AlwaysTrue`), or none lies in any
    /// (`AlwaysFalse`), when `element`'s type is made of int literals, bool literals and ranges.
    /// `range.__contains__` answers by arithmetic exactly for those, and compares by `==` with
    /// each element for anything else, so `1.0 in range(3)` is `True`
    pub(crate) fn contains(self, db: &'db dyn Db, element: Type<'db>) -> Option<Truthiness> {
        let Some(ArgumentSet::Known(values)) = ArgumentSet::of(db, Some(element)) else {
            return None;
        };
        let shape = self.shape(db);

        let lies_in_every_interval = values.iter().all(|value| {
            let (lower, upper) = (value.lower_end(), value.upper_end());
            shape
                .positive
                .is_none_or(|_| lower >= shape.start.upper && upper < shape.stop.lower)
                && shape
                    .negative
                    .is_none_or(|_| upper <= shape.start.lower && lower > shape.stop.upper)
        });
        // how far a single value lies from a literal `start`
        let offset = match (shape.start_value, values.as_slice()) {
            (Some(start), [value]) if value.is_single() => value
                .lower()
                .map(|value| i128::from(value) - i128::from(start)),
            _ => None,
        };
        let lies_on_every_step = shape.steps_are_units
            || offset.is_some_and(|offset| {
                offset == 0
                    || shape
                        .step_value
                        .is_some_and(|step| offset % i128::from(step) == 0)
            });
        if lies_in_every_interval && lies_on_every_step {
            return Some(Truthiness::AlwaysTrue);
        }

        // the steps reached from a literal `start` by a literal `step`
        let progression = shape.start_value.zip(shape.step_value);
        let reachable = |hull: Option<Hull>| {
            hull.is_some_and(|hull| {
                values.iter().any(|value| {
                    Hull::of_interval(*value)
                        .intersection(hull)
                        .is_some_and(|overlap| {
                            progression.is_none_or(|(start, step)| overlap.holds_step(start, step))
                        })
                })
            })
        };
        if reachable(shape.positive_values()) || reachable(shape.negative_values()) {
            Some(Truthiness::Ambiguous)
        } else {
            Some(Truthiness::AlwaysFalse)
        }
    }

    /// the type of `len()` of the ranges: the smallest range holding every length, or the length
    /// as a literal when there is one. a length past `2**31 - 1` is no literal, since `len()`
    /// raises for it on some platform, and gives `None`
    ///
    /// only a single length is checked against that limit. a literal says the call was carried
    /// out and gave that value, which ty relies on elsewhere to know an expression cannot raise
    /// (see `ide_support::folds_to_a_literal`); a range of lengths says only that any value
    /// `len()` returns lies inside it, which stays true when it raises instead
    pub(crate) fn len_type(self, db: &'db dyn Db) -> Option<Type<'db>> {
        let shape = self.shape(db);
        let ascending = shape.positive.map(|step| {
            Hull::lengths(
                shape.stop.lower.lower_sum(shape.start.upper.negated()),
                shape.stop.upper.upper_sum(shape.start.lower.negated()),
                step,
            )
        });
        let descending = shape.negative.map(|step| {
            Hull::lengths(
                shape.start.lower.lower_sum(shape.stop.upper.negated()),
                shape.start.upper.upper_sum(shape.stop.lower.negated()),
                Hull {
                    lower: step.upper.negated(),
                    upper: step.lower.negated(),
                },
            )
        });
        let lengths = [ascending, descending]
            .into_iter()
            .flatten()
            .reduce(Hull::hull)?;
        match (lengths.lower, lengths.upper) {
            (End::Finite(lower), End::Finite(upper))
                if lower == upper && lower > LARGEST_LITERAL_LENGTH =>
            {
                None
            }
            _ => Some(lengths.to_type(db)),
        }
    }

    /// whether every range this instance stands for is one `other` stands for: each argument set
    /// lies in `other`'s, an unknown one lying only in an unknown one
    pub(crate) fn is_subset_of(self, db: &'db dyn Db, other: Self) -> bool {
        self.arguments(db)
            .into_iter()
            .zip(other.arguments(db))
            .all(|(argument, other)| match (argument, other) {
                (_, ArgumentSet::Unknown) => true,
                (ArgumentSet::Unknown, ArgumentSet::Known(_)) => false,
                (ArgumentSet::Known(intervals), ArgumentSet::Known(covers)) => intervals
                    .iter()
                    .all(|interval| interval.uncovered_by(&covers).is_empty()),
            })
    }

    /// whether no range is one both stand for: some pair of argument sets share no value. a
    /// range known empty and one known non-empty always differ in some argument set, since the
    /// emptiness is read from the sets
    pub(crate) fn is_disjoint_from(self, db: &'db dyn Db, other: Self) -> bool {
        self.arguments(db)
            .into_iter()
            .zip(other.arguments(db))
            .any(|(argument, other)| match (argument, other) {
                (ArgumentSet::Known(left), ArgumentSet::Known(right)) => !left
                    .iter()
                    .any(|left| right.iter().any(|right| left.overlaps(*right))),
                _ => false,
            })
    }

    /// the instance standing for every range either stands for, and possibly more: each argument
    /// set is the join of the two
    pub(crate) fn join(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        other: Self,
    ) -> Type<'db> {
        let join = |left: Option<Type<'db>>, right: Option<Type<'db>>| {
            Some(UnionType::from_two_elements(db, env, left?, right?))
        };
        Self::of_arguments(
            db,
            env,
            join(self.start(db), other.start(db)),
            join(self.stop(db), other.stop(db)),
            join(self.step(db), other.step(db)),
        )
    }
}

/// the values an argument's type allows
#[derive(Clone, Debug, PartialEq, Eq)]
enum ArgumentSet {
    /// any value
    Unknown,
    /// the values of these intervals, sorted by their lower ends
    Known(Vec<IntInterval>),
}

impl ArgumentSet {
    /// the values of `ty`, or `None` when it has none
    fn of(db: &dyn Db, ty: Option<Type<'_>>) -> Option<Self> {
        let Some(ty) = ty else {
            return Some(Self::Unknown);
        };
        let members = match &ty {
            Type::Union(union) => union.elements(db),
            Type::Never => &[],
            other => slice::from_ref(other),
        };
        let intervals: Option<Vec<IntInterval>> = members
            .iter()
            .map(|member| match member {
                Type::LiteralValue(literal) => IntInterval::of_operand(db, *literal),
                _ => None,
            })
            .collect();
        match intervals {
            None => Some(Self::Unknown),
            Some(intervals) if intervals.is_empty() => None,
            Some(mut intervals) => {
                intervals.sort_by_key(|interval| interval.lower_end());
                Some(Self::Known(intervals))
            }
        }
    }

    /// the set without 0, or `None` when nothing is left
    fn without_zero(self) -> Option<Self> {
        let Self::Known(intervals) = self else {
            return Some(self);
        };
        let zero = IntInterval::single(0);
        let mut pieces = Vec::with_capacity(intervals.len() + 1);
        for interval in intervals {
            if interval.contains_value(0) {
                // both pieces have an end at -1 or 1, so each has a spelling
                let [below, above] = interval.difference(zero)?;
                pieces.extend(below);
                pieces.extend(above);
            } else {
                pieces.push(interval);
            }
        }
        (!pieces.is_empty()).then_some(Self::Known(pieces))
    }

    fn into_type<'db>(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Option<Type<'db>> {
        match self {
            Self::Unknown => None,
            Self::Known(intervals) => Some(UnionType::from_elements(
                db,
                env,
                intervals
                    .into_iter()
                    .map(|interval| interval.to_type(db, false)),
            )),
        }
    }

    fn hull(&self) -> Hull {
        match self {
            Self::Unknown => Hull {
                lower: End::NegInf,
                upper: End::PosInf,
            },
            Self::Known(intervals) => Hull::of(intervals.iter().copied()).unwrap_or(Hull {
                lower: End::NegInf,
                upper: End::PosInf,
            }),
        }
    }

    fn single_value(&self) -> Option<i64> {
        match self {
            Self::Known(intervals) => match intervals.as_slice() {
                [interval] if interval.is_single() => interval.lower(),
                _ => None,
            },
            Self::Unknown => None,
        }
    }

    /// whether every value is 1 or -1
    fn is_known_within_units(&self) -> bool {
        match self {
            Self::Known(intervals) => intervals.iter().all(|interval| {
                [-1, 1]
                    .iter()
                    .any(|unit| IntInterval::single(*unit).contains(*interval))
            }),
            Self::Unknown => false,
        }
    }
}

/// the smallest and largest of some values, an infinite end where they are unbounded
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct Hull {
    lower: End,
    upper: End,
}

impl Hull {
    fn of_interval(interval: IntInterval) -> Self {
        Self {
            lower: interval.lower_end(),
            upper: interval.upper_end(),
        }
    }

    fn of(intervals: impl Iterator<Item = IntInterval>) -> Option<Self> {
        intervals.map(Self::of_interval).reduce(Self::hull)
    }

    fn hull(self, other: Self) -> Self {
        Self {
            lower: self.lower.min(other.lower),
            upper: self.upper.max(other.upper),
        }
    }

    /// the hull from `lower` to `upper`, or `None` when it holds no value
    fn between(lower: End, upper: End) -> Option<Self> {
        (lower <= upper).then_some(Self { lower, upper })
    }

    fn intersection(self, other: Self) -> Option<Self> {
        Self::between(self.lower.max(other.lower), self.upper.min(other.upper))
    }

    /// whether some value here is `start` plus a multiple of `step`
    fn holds_step(self, start: i64, step: i64) -> bool {
        let (End::Finite(lower), End::Finite(upper)) = (self.lower, self.upper) else {
            return true;
        };
        let step = i128::from(step).abs();
        let first = lower + (i128::from(start) - lower).rem_euclid(step);
        first <= upper
    }

    /// the lengths of the ranges whose `stop - start` (or `start - stop` counting down) lies
    /// between `span_lower` and `span_upper`, and whose step's size lies in `step`
    fn lengths(span_lower: End, span_upper: End, step: Self) -> Self {
        let ceil_div = |span: i128, step: i128| (span + step - 1) / step;
        let lower = match (span_lower, step.upper) {
            (End::Finite(span), End::Finite(step)) if span > 0 => End::Finite(ceil_div(span, step)),
            (End::Finite(span), _) if span > 0 => End::Finite(1),
            _ => End::Finite(0),
        };
        let upper = match (span_upper, step.lower) {
            (End::Finite(span), End::Finite(step)) if span > 0 => End::Finite(ceil_div(span, step)),
            (End::PosInf, _) => End::PosInf,
            _ => End::Finite(0),
        };
        Self { lower, upper }
    }

    fn to_type(self, db: &dyn Db) -> Type<'_> {
        IntInterval::from_ends(self.lower, self.upper).to_type(db, true)
    }
}

/// the hulls of an instance's argument sets, and the facts read from them
struct Shape {
    start: Hull,
    stop: Hull,
    /// `start`, when it is one literal
    start_value: Option<i64>,
    /// `step`, when it is one literal
    step_value: Option<i64>,
    /// whether every step is 1 or -1, so that a range holds every value between its ends
    steps_are_units: bool,
    /// the hull of the positive steps, if any
    positive: Option<Hull>,
    /// the hull of the negative steps, if any
    negative: Option<Hull>,
}

impl Shape {
    /// the values a range with a positive step can yield: from `start` up to `stop - 1`
    fn positive_values(&self) -> Option<Hull> {
        self.positive?;
        Hull::between(self.start.lower, self.stop.upper.plus(-1))
    }

    /// the values a range with a negative step can yield: from `start` down to `stop + 1`
    fn negative_values(&self) -> Option<Hull> {
        self.negative?;
        Hull::between(self.stop.lower.plus(1), self.start.upper)
    }
}
