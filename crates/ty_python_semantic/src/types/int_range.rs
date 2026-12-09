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
    use super::IntInterval;
    use crate::db::tests::setup_db;
    use crate::types::{KnownClass, UnionType};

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
        let kept = UnionType::from_two_elements(&db, &env, unpromotable_three, promotable_range);
        assert_eq!(
            kept.expect_union().elements(&db),
            &[unpromotable_three, promotable_range]
        );
    }
}
