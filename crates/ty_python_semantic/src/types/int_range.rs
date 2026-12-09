//! basedpython integer range types: `ty_extensions.Range[start, stop]`, the set of exact `int`
//! values `v` with `start <= v < stop`
//!
//! ```py
//! from ty_extensions import Range
//!
//! def f(x: Range[0, 10]): ...
//! ```
//!
//! the values are exact `int`s, as a `Literal[1]` is: an instance of a subclass of `int` is not in
//! a range, and neither is `True` or `False`. a range is a literal kind, so promotion, the literal
//! flags and the fallback to `int` apply to it as to an int literal
//!
//! the half-open form is only the spelling. a range holds its ends inclusively, as an
//! [`IntInterval`], and an end that is `None` is open. the only constructor,
//! [`IntInterval::to_type`], keeps each set to one spelling where it can: an empty range is
//! `Never`, a range of one value is that int literal, and anything else is a range of at least
//! two values

use crate::Db;
use crate::types::{LiteralValueType, LiteralValueTypeKind, Type};
use smallvec::SmallVec;

/// a range of at least two exact `int`s, built only through [`IntInterval::to_type`]
#[salsa::interned(debug, constructor=new_internal, heap_size=ruff_memory_usage::heap_size)]
pub struct IntRangeType<'db> {
    /// the smallest value, or `None` when the range is open below
    #[returns(copy)]
    lower: Option<i64>,
    /// the largest value, or `None` when the range is open above
    #[returns(copy)]
    upper: Option<i64>,
}

// the salsa heap is tracked separately
impl get_size2::GetSize for IntRangeType<'_> {}

impl<'db> IntRangeType<'db> {
    pub(crate) fn interval(self, db: &'db dyn Db) -> IntInterval {
        IntInterval {
            lower: self.lower(db),
            upper: self.upper(db),
        }
    }
}

/// a non-empty set of consecutive exact `int`s, with inclusive ends. an end that is `None` is
/// open, and holds every int past it, including those no `i64` can name
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct IntInterval {
    lower: Option<i64>,
    upper: Option<i64>,
}

impl IntInterval {
    /// the interval between two inclusive ends, or `None` when it holds no value
    pub(crate) fn new(lower: Option<i64>, upper: Option<i64>) -> Option<Self> {
        Self::from_wide(wide_lower(lower), wide_upper(upper))
    }

    pub(crate) const fn single(value: i64) -> Self {
        Self {
            lower: Some(value),
            upper: Some(value),
        }
    }

    /// the interval a literal holds, when it is an int literal or a range
    pub(crate) fn of_literal(db: &dyn Db, literal: LiteralValueType<'_>) -> Option<Self> {
        match literal.kind() {
            LiteralValueTypeKind::Int(value) => Some(Self::single(value.as_i64())),
            LiteralValueTypeKind::IntRange(range) => Some(range.interval(db)),
            LiteralValueTypeKind::Bool(_)
            | LiteralValueTypeKind::String(_)
            | LiteralValueTypeKind::Enum(_)
            | LiteralValueTypeKind::LiteralString
            | LiteralValueTypeKind::Bytes(_)
            | LiteralValueTypeKind::Float(_)
            | LiteralValueTypeKind::Complex(_)
            | LiteralValueTypeKind::Template(_) => None,
        }
    }

    /// the interval a type holds, when it is an int literal or a range
    pub(crate) fn of_type(db: &dyn Db, ty: Type<'_>) -> Option<Self> {
        match ty {
            Type::LiteralValue(literal) => Self::of_literal(db, literal),
            _ => None,
        }
    }

    /// whether this interval holds one value, as an int literal does
    pub(crate) fn is_single(self) -> bool {
        self.lower.is_some() && self.lower == self.upper
    }

    /// the smallest interval holding both
    pub(crate) fn hull(self, other: Self) -> Self {
        Self {
            lower: narrow_end(wide_lower(self.lower).min(wide_lower(other.lower))),
            upper: narrow_end(wide_upper(self.upper).max(wide_upper(other.upper))),
        }
    }

    pub(crate) const fn lower(self) -> Option<i64> {
        self.lower
    }

    pub(crate) const fn upper(self) -> Option<i64> {
        self.upper
    }

    /// the value after the largest one, as `range()`'s `stop` spells it, which may be one past
    /// `i64::MAX`
    pub(crate) fn stop(self) -> Option<i128> {
        self.upper.map(|upper| i128::from(upper) + 1)
    }

    pub(crate) fn contains_value(self, value: i64) -> bool {
        let value = i128::from(value);
        wide_lower(self.lower) <= value && value <= wide_upper(self.upper)
    }

    /// whether every value of `other` is one of `self`'s
    pub(crate) fn contains(self, other: Self) -> bool {
        wide_lower(self.lower) <= wide_lower(other.lower)
            && wide_upper(other.upper) <= wide_upper(self.upper)
    }

    pub(crate) fn overlaps(self, other: Self) -> bool {
        self.intersection(other).is_some()
    }

    /// the values both intervals hold, or `None` when they share none
    pub(crate) fn intersection(self, other: Self) -> Option<Self> {
        Self::from_wide(
            wide_lower(self.lower).max(wide_lower(other.lower)),
            wide_upper(self.upper).min(wide_upper(other.upper)),
        )
    }

    /// the values of `self` that `other` does not hold: at most a piece below `other` and a piece
    /// above it.
    ///
    /// `None` when a piece holds only values past what `i64` can bound from the other side, as
    /// `Range[0, None]` without `Range[0, 2**63]` does: every int from `2**63` up has no spelling
    pub(crate) fn difference(self, other: Self) -> Option<[Option<Self>; 2]> {
        let (lower, upper) = (wide_lower(self.lower), wide_upper(self.upper));
        let (other_lower, other_upper) = (wide_lower(other.lower), wide_upper(other.upper));
        if other_upper < lower || upper < other_lower {
            return Some([Some(self), None]);
        }
        let below = if lower < other_lower {
            Some(Self::from_wide_exact(lower, other_lower - 1)?)
        } else {
            None
        };
        let above = if other_upper < upper {
            Some(Self::from_wide_exact(other_upper + 1, upper)?)
        } else {
            None
        };
        Some([below, above])
    }

    /// the pieces of `self` that none of `covers` holds, given `covers` sorted by their lower ends.
    ///
    /// a piece holding only ints past what `i64` can bound from the other side (`Range[0, None]`
    /// without `Range[0, 2**63]`) has no spelling, and is given as the smallest range holding it,
    /// which is one value larger. asking whether every piece lies somewhere stays sound with it
    pub(crate) fn uncovered_by(self, covers: &[Self]) -> Vec<Self> {
        let upper = wide_upper(self.upper);
        let mut cursor = wide_lower(self.lower);
        let mut pieces = Vec::new();
        for cover in covers {
            let (cover_lower, cover_upper) = (wide_lower(cover.lower), wide_upper(cover.upper));
            if cover_lower > cursor {
                if cover_lower > upper {
                    break;
                }
                pieces.push(Self::from_wide_clamped(cursor, cover_lower - 1));
            }
            if cover_upper >= upper {
                return pieces;
            }
            cursor = cursor.max(cover_upper + 1);
        }
        pieces.push(Self::from_wide_clamped(cursor, upper));
        pieces
    }

    /// the type of exactly this interval's values: an int literal when it holds one value, else a
    /// range
    pub(crate) fn to_type(self, db: &dyn Db, promotable: bool) -> Type<'_> {
        Type::LiteralValue(self.to_literal(db, promotable))
    }

    /// the literal of exactly this interval's values. see [`Self::to_type`]
    pub(crate) fn to_literal(self, db: &dyn Db, promotable: bool) -> LiteralValueType<'_> {
        match (self.lower, self.upper) {
            (Some(lower), Some(upper)) if lower == upper => {
                LiteralValueType::new(lower, promotable)
            }
            (lower, upper) => LiteralValueType::new(
                LiteralValueTypeKind::IntRange(IntRangeType::new_internal(db, lower, upper)),
                promotable,
            ),
        }
    }

    /// an interval between ends that may be open (`i128::MIN`, `i128::MAX`), or `None` when it is
    /// empty. a closed end past `i64` cannot arise here, since both ends come from `i64` bounds
    fn from_wide(lower: i128, upper: i128) -> Option<Self> {
        (lower <= upper).then(|| Self {
            lower: narrow_end(lower),
            upper: narrow_end(upper),
        })
    }

    /// as [`Self::from_wide`] for a non-empty interval, but `None` when a closed end lies past
    /// `i64`
    fn from_wide_exact(lower: i128, upper: i128) -> Option<Self> {
        let end = |end: i128| match end {
            i128::MIN | i128::MAX => Some(None),
            end => i64::try_from(end).ok().map(Some),
        };
        Some(Self {
            lower: end(lower)?,
            upper: end(upper)?,
        })
    }

    /// as [`Self::from_wide`] for a non-empty interval, with a closed end past `i64` moved back to
    /// the nearest end `i64` can hold
    fn from_wide_clamped(lower: i128, upper: i128) -> Self {
        let end = |end: i128| match end {
            i128::MIN | i128::MAX => None,
            end => Some(clamp_to_i64(end)),
        };
        Self {
            lower: end(lower),
            upper: end(upper),
        }
    }
}

/// a set of int literals and ranges in one canonical form: no two members overlap, a range
/// touches no other member, and a literal may touch another literal. so `Range[0, 5] |
/// Range[5, 9]` is held as `Range[0, 9]`, `Range[0, 5] | Literal[5]` as `Range[0, 6]`, and
/// `Literal[0, 1]` as written
///
/// the members are a function of the literals and ranges inserted, whatever their order: a
/// member is a range exactly when a range was inserted somewhere in the run of touching values
/// it spans. each member keeps the earliest position among the insertions it holds, so that the
/// members can be listed in the order they came in
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct IntervalSet {
    /// sorted by their lower ends
    members: Vec<PlacedInterval>,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct PlacedInterval {
    interval: IntInterval,
    position: usize,
}

impl PlacedInterval {
    fn wide_lower(self) -> i128 {
        wide_lower(self.interval.lower)
    }

    fn wide_upper(self) -> i128 {
        wide_upper(self.interval.upper)
    }
}

impl IntervalSet {
    pub(crate) fn is_empty(&self) -> bool {
        self.members.is_empty()
    }

    pub(crate) fn len(&self) -> usize {
        self.members.len()
    }

    pub(crate) fn intervals(&self) -> impl Iterator<Item = IntInterval> + '_ {
        self.members.iter().map(|member| member.interval)
    }

    /// add the values of `interval`, a literal when it holds one value and a range otherwise
    pub(crate) fn insert(&mut self, interval: IntInterval, position: usize) {
        let (lower, upper) = (wide_lower(interval.lower), wide_upper(interval.upper));
        // the members overlapping or touching `interval` are a contiguous run from here
        let start = self
            .members
            .partition_point(|member| member.wide_upper() < lower.saturating_sub(1));
        let run = self.members[start..]
            .iter()
            .take_while(|member| member.wide_lower() <= upper.saturating_add(1))
            .count();
        let neighbours = &mut self.members[start..start + run];

        if interval.is_single() {
            if let Some(member) = neighbours
                .iter_mut()
                .find(|member| member.interval.contains(interval))
            {
                member.position = member.position.min(position);
                return;
            }
            if neighbours.iter().all(|member| member.interval.is_single()) {
                let at = start + neighbours.partition_point(|member| member.wide_lower() < lower);
                self.members
                    .insert(at, PlacedInterval { interval, position });
                return;
            }
        }

        // a range merges with every member it overlaps or touches, and with those the merged
        // range then touches in turn, as with a run of literals ending next to it
        let (mut merged_lower, mut merged_upper, mut merged_position) = (lower, upper, position);
        let (mut first, mut end) = (start, start);
        loop {
            let absorbed = if let Some(next) = self.members.get(end)
                && next.wide_lower() <= merged_upper.saturating_add(1)
            {
                end += 1;
                *next
            } else if let Some(previous) = first.checked_sub(1).map(|index| self.members[index])
                && previous.wide_upper() >= merged_lower.saturating_sub(1)
            {
                first -= 1;
                previous
            } else {
                break;
            };
            merged_lower = merged_lower.min(absorbed.wide_lower());
            merged_upper = merged_upper.max(absorbed.wide_upper());
            merged_position = merged_position.min(absorbed.position);
        }
        let merged = PlacedInterval {
            interval: IntInterval {
                lower: narrow_end(merged_lower),
                upper: narrow_end(merged_upper),
            },
            position: merged_position,
        };
        self.members.splice(first..end, [merged]);
    }

    /// the values both sets hold. a piece is a literal when it holds one value
    pub(crate) fn overlap(&self, other: &Self) -> Self {
        let mut overlap = Self::default();
        for member in &self.members {
            let start = other
                .members
                .partition_point(|candidate| candidate.wide_upper() < member.wide_lower());
            for candidate in other.members[start..]
                .iter()
                .take_while(|candidate| candidate.wide_lower() <= member.wide_upper())
            {
                if let Some(piece) = member.interval.intersection(candidate.interval) {
                    overlap.insert(piece, member.position.min(candidate.position));
                }
            }
        }
        overlap
    }

    /// the earliest position of a member sharing a value with `interval`
    fn earliest_overlapping(&self, interval: IntInterval) -> Option<usize> {
        let start = self
            .members
            .partition_point(|member| member.wide_upper() < wide_lower(interval.lower));
        self.members[start..]
            .iter()
            .take_while(|member| member.wide_lower() <= wide_upper(interval.upper))
            .map(|member| member.position)
            .min()
    }

    /// the pieces of the members that `cut` holds none of, each with its member's position
    fn without(&self, cut: &Self) -> Vec<PlacedInterval> {
        if cut.is_empty() {
            return self.members.clone();
        }
        let mut pieces = Vec::with_capacity(self.members.len());
        for member in &self.members {
            let start = cut
                .members
                .partition_point(|covering| covering.wide_upper() < member.wide_lower());
            let covers: SmallVec<[IntInterval; 4]> = cut.members[start..]
                .iter()
                .take_while(|covering| covering.wide_lower() <= member.wide_upper())
                .map(|covering| covering.interval)
                .collect();
            if covers.is_empty() {
                pieces.push(*member);
            } else {
                pieces.extend(
                    member
                        .interval
                        .uncovered_by(&covers)
                        .into_iter()
                        .map(|interval| PlacedInterval {
                            interval,
                            position: member.position,
                        }),
                );
            }
        }
        pieces
    }
}

/// basedpython: the int literals and ranges of a union, kept as two [`IntervalSet`]s by
/// promotability
///
/// a value that is both promotable and unpromotable is unpromotable, so every value of the
/// unpromotable set is cut out of the promotable set when the members are read, and an
/// unpromotable value never drops into a promotable member. so an unpromotable `Literal[3]` next
/// to a promotable `Range[0, 10]` gives an unpromotable `Literal[3]` and a promotable
/// `Range[0, 3] | Range[4, 10]`
///
/// the promotable set is kept as inserted and only cut when it is read. cutting it on insertion
/// would make the members depend on the order of insertion: a promotable range made only of
/// unpromotable values would vanish before a promotable literal next to it could merge with it
///
/// everything here is arithmetic on the values, with no relation query, so it holds in cycle
/// recovery too
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct IntSet {
    unpromotable: IntervalSet,
    promotable: IntervalSet,
    next_position: usize,
}

impl IntSet {
    pub(crate) fn is_empty(&self) -> bool {
        self.unpromotable.is_empty() && self.promotable.is_empty()
    }

    pub(crate) fn insert(&mut self, interval: IntInterval, promotable: bool) {
        let position = self.next_position;
        self.next_position += 1;
        if promotable {
            self.promotable.insert(interval, position);
        } else {
            // a value also added as promotable keeps the place it was first added in
            let position = self
                .promotable
                .earliest_overlapping(interval)
                .map_or(position, |earlier| earlier.min(position));
            self.unpromotable.insert(interval, position);
        }
    }

    /// the members, each an interval with whether it is promotable, in the order they were added
    pub(crate) fn members(&self) -> Vec<(IntInterval, bool)> {
        let mut members: Vec<(PlacedInterval, bool)> = self
            .unpromotable
            .members
            .iter()
            .map(|member| (*member, false))
            .chain(
                self.promotable
                    .without(&self.unpromotable)
                    .into_iter()
                    .map(|member| (member, true)),
            )
            .collect();
        members.sort_by_key(|(member, _)| (member.position, member.wide_lower()));
        members
            .into_iter()
            .map(|(member, promotable)| (member.interval, promotable))
            .collect()
    }

    /// one of the members, without listing them all
    pub(crate) fn any_member(&self) -> Option<(IntInterval, bool)> {
        if let Some(member) = self.unpromotable.members.first() {
            return Some((member.interval, false));
        }
        self.promotable
            .members
            .first()
            .map(|member| (member.interval, true))
    }

    pub(crate) fn member_count(&self) -> usize {
        if self.unpromotable.is_empty() {
            self.promotable.len()
        } else {
            self.unpromotable.len() + self.promotable.without(&self.unpromotable).len()
        }
    }

    /// keep the members, in the order [`Self::members`] lists them, for which `keep` says so
    pub(crate) fn retain(&mut self, mut keep: impl FnMut() -> bool) {
        let mut retained = Self::default();
        for (interval, promotable) in self.members() {
            if keep() {
                retained.insert(interval, promotable);
            }
        }
        *self = retained;
    }

    /// the one range spanning every member, with `interval` added. it is promotable only when
    /// every value is, so that every member is redundant with it
    pub(crate) fn hull_with(&self, interval: IntInterval, promotable: bool) -> (IntInterval, bool) {
        let hull = self
            .unpromotable
            .intervals()
            .chain(self.promotable.intervals())
            .fold(interval, IntInterval::hull);
        (hull, promotable && self.unpromotable.is_empty())
    }

    /// the one range spanning every member, or `None` for an empty set
    pub(crate) fn hull(&self) -> Option<(IntInterval, bool)> {
        let (first, promotable) = self.any_member()?;
        Some(self.hull_with(first, promotable))
    }
}

/// basedpython: a union's elements with its int literals and ranges merged as one
/// [`IntervalSet`] merges them, whatever their promotability, since promotability is not
/// displayed. so an unpromotable `Literal[3]` between the promotable pieces `Range[0, 3]` and
/// `Range[4, 10]` is shown as `Range[0, 10]`, while `Literal[0, 1]` is shown as written. a merged
/// range takes the place of the earliest element it holds
///
/// `None` when no member merges
pub(crate) fn merged_int_members<'db>(
    db: &'db dyn Db,
    elements: &[Type<'db>],
) -> Option<Vec<Type<'db>>> {
    let mut ints = IntervalSet::default();
    let mut int_count = 0;
    let mut has_range = false;
    for (position, element) in elements.iter().enumerate() {
        if let Some(interval) = IntInterval::of_type(db, *element) {
            has_range |= !interval.is_single();
            int_count += 1;
            ints.insert(interval, position);
        }
    }
    // literals alone never merge
    if !has_range || ints.len() == int_count {
        return None;
    }
    let mut placed: Vec<(usize, Type<'db>)> = elements
        .iter()
        .enumerate()
        .filter(|(_, element)| IntInterval::of_type(db, **element).is_none())
        .map(|(position, element)| (position, *element))
        .collect();
    placed.extend(ints.members.iter().map(|member| {
        let original = elements[member.position];
        let ty = if IntInterval::of_type(db, original) == Some(member.interval) {
            original
        } else {
            member.interval.to_type(db, false)
        };
        (member.position, ty)
    }));
    placed.sort_by_key(|(position, _)| *position);
    Some(placed.into_iter().map(|(_, ty)| ty).collect())
}

fn clamp_to_i64(value: i128) -> i64 {
    i64::try_from(value).unwrap_or(if value < 0 { i64::MIN } else { i64::MAX })
}

fn wide_lower(lower: Option<i64>) -> i128 {
    lower.map_or(i128::MIN, i128::from)
}

fn wide_upper(upper: Option<i64>) -> i128 {
    upper.map_or(i128::MAX, i128::from)
}

fn narrow_end(end: i128) -> Option<i64> {
    i64::try_from(end).ok()
}

#[cfg(test)]
mod tests {
    use super::{IntInterval, IntSet, IntervalSet};
    use crate::db::tests::setup_db;
    use crate::types::{KnownClass, UnionType};
    use itertools::Itertools;

    fn interval(lower: Option<i64>, upper: Option<i64>) -> IntInterval {
        IntInterval::new(lower, upper).expect("a non-empty interval")
    }

    #[test]
    fn empty_intervals() {
        assert_eq!(IntInterval::new(Some(5), Some(4)), None);
        assert!(IntInterval::new(Some(5), Some(5)).is_some());
        assert!(IntInterval::new(None, None).is_some());
    }

    #[test]
    fn containment() {
        let outer = interval(Some(0), Some(9));
        assert!(outer.contains(interval(Some(2), Some(5))));
        assert!(!outer.contains(interval(Some(2), Some(10))));
        assert!(interval(None, Some(9)).contains(outer));
        assert!(!outer.contains(interval(None, Some(5))));
        assert!(outer.contains_value(0) && outer.contains_value(9) && !outer.contains_value(10));
    }

    #[test]
    fn intersections() {
        assert_eq!(
            interval(Some(0), Some(9)).intersection(interval(Some(5), None)),
            Some(interval(Some(5), Some(9)))
        );
        assert_eq!(
            interval(Some(0), Some(4)).intersection(interval(Some(5), None)),
            None
        );
    }

    #[test]
    fn uncovered_pieces() {
        let outer = interval(Some(0), Some(9));
        assert_eq!(
            outer.uncovered_by(&[interval(Some(0), Some(4)), interval(Some(5), Some(9))]),
            vec![]
        );
        assert_eq!(
            outer.uncovered_by(&[
                interval(None, Some(1)),
                IntInterval::single(4),
                interval(Some(6), Some(7))
            ]),
            vec![
                interval(Some(2), Some(3)),
                IntInterval::single(5),
                interval(Some(8), Some(9))
            ]
        );
        assert_eq!(outer.uncovered_by(&[interval(Some(20), None)]), vec![outer]);
        // the ints from `2**63` up have no spelling, so the piece holding them is one larger
        assert_eq!(
            interval(Some(0), None).uncovered_by(&[interval(Some(0), Some(i64::MAX))]),
            vec![interval(Some(i64::MAX), None)]
        );
    }

    #[test]
    fn differences() {
        let outer = interval(Some(0), Some(9));
        assert_eq!(
            outer.difference(IntInterval::single(5)),
            Some([
                Some(interval(Some(0), Some(4))),
                Some(interval(Some(6), Some(9)))
            ])
        );
        assert_eq!(
            outer.difference(interval(None, Some(4))),
            Some([None, Some(interval(Some(5), Some(9)))])
        );
        assert_eq!(outer.difference(interval(None, None)), Some([None, None]));
        assert_eq!(
            outer.difference(interval(Some(20), None)),
            Some([Some(outer), None])
        );
        // the ints from `2**63` up have no spelling
        assert_eq!(
            interval(Some(0), None).difference(interval(Some(0), Some(i64::MAX))),
            None
        );
        assert_eq!(
            interval(None, Some(0)).difference(interval(Some(i64::MIN), Some(5))),
            None
        );
    }

    #[test]
    fn a_promotable_range_promotes_to_int() {
        let db = setup_db();
        let env = db.program_environment();
        let range = interval(Some(0), Some(9)).to_type(&db, true);
        assert_eq!(
            range.promote_numbers(&db, &env, crate::types::NumericPromotion::SpecialCase),
            KnownClass::Int.to_instance(&db, &env)
        );
    }

    #[test]
    fn an_unpromotable_value_is_kept_beside_a_promotable_range() {
        let db = setup_db();
        let env = db.program_environment();
        let promotable_range = interval(Some(0), Some(9)).to_type(&db, true);
        let unpromotable_range = interval(Some(0), Some(9)).to_type(&db, false);
        let promotable_three = interval(Some(3), Some(3)).to_type(&db, true);
        let unpromotable_three = interval(Some(3), Some(3)).to_type(&db, false);

        assert_eq!(
            UnionType::from_two_elements(&db, &env, promotable_three, unpromotable_range),
            unpromotable_range
        );
        assert_eq!(
            UnionType::from_two_elements(&db, &env, promotable_range, unpromotable_range),
            unpromotable_range
        );
        // the unpromotable value is cut out of the promotable range, whichever comes first
        let pieces = [
            unpromotable_three,
            interval(Some(0), Some(2)).to_type(&db, true),
            interval(Some(4), Some(9)).to_type(&db, true),
        ];
        let kept = UnionType::from_two_elements(&db, &env, unpromotable_three, promotable_range);
        assert_eq!(kept.expect_union().elements(&db), &pieces);
        let kept = UnionType::from_two_elements(&db, &env, promotable_range, unpromotable_three);
        assert_eq!(
            kept.expect_union().elements(&db),
            &[pieces[1], pieces[0], pieces[2]]
        );

        // promotability is not displayed, so the pieces are shown as the values they hold
        assert_eq!(kept.display(&db, &env).to_string(), "Range[0, 10]");
        assert_eq!(
            kept.promote_numbers(&db, &env, crate::types::NumericPromotion::SpecialCase),
            KnownClass::Int.to_instance(&db, &env)
        );
    }

    fn insert_all(insertions: &[(IntInterval, bool)]) -> IntSet {
        let mut set = IntSet::default();
        for &(interval, promotable) in insertions {
            set.insert(interval, promotable);
        }
        set
    }

    /// the members as a set, without the order they are listed in
    fn sorted_members(set: &IntSet) -> Vec<(Option<i64>, Option<i64>, bool)> {
        let mut members: Vec<_> = set
            .members()
            .into_iter()
            .map(|(interval, promotable)| (interval.lower(), interval.upper(), promotable))
            .collect();
        members.sort_unstable();
        members
    }

    #[test]
    fn interval_set_merges() {
        let merged = |insertions: &[IntInterval]| {
            let mut set = IntervalSet::default();
            for (position, interval) in insertions.iter().enumerate() {
                set.insert(*interval, position);
            }
            set.intervals().collect::<Vec<_>>()
        };
        let single = IntInterval::single;
        // a member inside another is dropped
        assert_eq!(
            merged(&[
                interval(Some(0), Some(9)),
                single(5),
                interval(Some(2), Some(3))
            ]),
            [interval(Some(0), Some(9))]
        );
        // members that overlap or touch merge
        assert_eq!(
            merged(&[interval(Some(0), Some(4)), interval(Some(5), Some(8))]),
            [interval(Some(0), Some(8))]
        );
        assert_eq!(
            merged(&[interval(Some(0), Some(4)), single(5)]),
            [interval(Some(0), Some(5))]
        );
        // two literals do not merge with each other
        assert_eq!(merged(&[single(0), single(1)]), [single(0), single(1)]);
        // a range merges with the run of literals next to it, and with a range past them
        assert_eq!(
            merged(&[single(3), single(4), interval(Some(7), Some(9)), single(6)]),
            [single(3), single(4), interval(Some(6), Some(9))]
        );
        assert_eq!(
            merged(&[
                single(3),
                single(4),
                interval(Some(7), Some(9)),
                single(6),
                single(5)
            ]),
            [interval(Some(3), Some(9))]
        );
        assert_eq!(
            merged(&[single(3), single(4), interval(Some(5), Some(6))]),
            [interval(Some(3), Some(6))]
        );
        assert_eq!(
            merged(&[
                single(0),
                interval(Some(4), None),
                single(2),
                interval(Some(1), Some(3))
            ]),
            [interval(Some(0), None)]
        );
    }

    #[test]
    fn int_set_members_do_not_depend_on_insertion_order() {
        let insertions = [
            (IntInterval::single(1), false),
            (IntInterval::single(2), false),
            (interval(Some(1), Some(2)), true),
            (IntInterval::single(3), true),
            (IntInterval::single(4), true),
            (interval(Some(8), Some(9)), true),
            (IntInterval::single(9), false),
            (IntInterval::single(6), true),
        ];
        let expected = sorted_members(&insert_all(&insertions));
        // the promotable range made only of unpromotable values still merges with the promotable
        // literals next to it
        assert_eq!(
            expected,
            [
                (Some(1), Some(1), false),
                (Some(2), Some(2), false),
                (Some(3), Some(4), true),
                (Some(6), Some(6), true),
                (Some(8), Some(8), true),
                (Some(9), Some(9), false),
            ]
        );
        for permutation in insertions.iter().copied().permutations(insertions.len()) {
            assert_eq!(sorted_members(&insert_all(&permutation)), expected);
        }
    }

    #[test]
    fn int_set_lists_members_in_insertion_order() {
        let set = insert_all(&[
            (IntInterval::single(100), true),
            (IntInterval::single(5), true),
            (interval(Some(0), Some(9)), true),
            (IntInterval::single(100), false),
        ]);
        assert_eq!(
            set.members(),
            [
                (IntInterval::single(100), false),
                (interval(Some(0), Some(9)), true),
            ]
        );
        assert_eq!(set.member_count(), 2);
    }

    #[test]
    fn int_set_hull_is_promotable_only_without_unpromotable_values() {
        let promotable = insert_all(&[
            (IntInterval::single(0), true),
            (IntInterval::single(5), true),
        ]);
        assert_eq!(promotable.hull(), Some((interval(Some(0), Some(5)), true)));
        assert_eq!(
            promotable.hull_with(IntInterval::single(9), false),
            (interval(Some(0), Some(9)), false)
        );
        let mixed = insert_all(&[
            (IntInterval::single(0), true),
            (IntInterval::single(5), false),
        ]);
        assert_eq!(mixed.hull(), Some((interval(Some(0), Some(5)), false)));
    }
}
