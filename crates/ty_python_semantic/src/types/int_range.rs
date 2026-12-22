//! basedpython integer range types: `basedpython_extensions.LiteralRange[start, stop]`, the set of
//! exact `int` values `v` with `start <= v < stop`
//!
//! ```py
//! from basedpython_extensions import LiteralRange
//!
//! def f(x: LiteralRange[0, 10]): ...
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

use std::cell::RefCell;
use std::collections::VecDeque;

use crate::types::visitor::any_over_type;
use crate::types::{LiteralValueType, LiteralValueTypeKind, Type};
use crate::{Db, ProgramEnvironment};
use ruff_python_ast as ast;
use ty_python_core::Truthiness;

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
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, get_size2::GetSize)]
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
        Self::of_literal_kind(db, literal.kind())
    }

    /// as [`Self::of_literal`], for a literal's kind
    fn of_literal_kind(db: &dyn Db, literal: LiteralValueTypeKind<'_>) -> Option<Self> {
        match literal {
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
    /// `LiteralRange[0, None]` without `LiteralRange[0, 2**63]` does: every int from `2**63` up has
    /// no spelling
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
    /// a piece holding only ints past what `i64` can bound from the other side
    /// (`LiteralRange[0, None]` without `LiteralRange[0, 2**63]`) has no spelling, and is given as
    /// the smallest range holding it, which is one value larger. asking whether every piece lies
    /// somewhere stays sound with it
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

    /// the values an arithmetic operand stands for: an int literal, a bool literal as its value
    /// (as the int literal folds take it), or a range
    pub(crate) fn of_operand(db: &dyn Db, literal: LiteralValueType<'_>) -> Option<Self> {
        Self::of_operand_kind(db, literal.kind())
    }

    /// as [`Self::of_operand`], for a literal's kind
    pub(crate) fn of_operand_kind(db: &dyn Db, literal: LiteralValueTypeKind<'_>) -> Option<Self> {
        match literal {
            LiteralValueTypeKind::Bool(value) => Some(Self::single(i64::from(value))),
            _ => Self::of_literal_kind(db, literal),
        }
    }

    pub(crate) fn lower_end(self) -> End {
        self.lower.map_or(End::NegInf, End::finite)
    }

    pub(crate) fn upper_end(self) -> End {
        self.upper.map_or(End::PosInf, End::finite)
    }

    /// the interval between two ends computed by arithmetic. an end past what `i64` can bound on
    /// its own side is open, which holds the true value; an end past `i64` on the other side
    /// (a lower end above `i64::MAX`) is moved back to the nearest `i64`, which still holds it
    pub(crate) fn from_ends(lower: End, upper: End) -> Self {
        let lower = match lower {
            End::NegInf => None,
            End::Finite(value) => i64::try_from(value)
                .ok()
                .or_else(|| (value > 0).then_some(i64::MAX)),
            End::PosInf => Some(i64::MAX),
        };
        let upper = match upper {
            End::PosInf => None,
            End::Finite(value) => i64::try_from(value)
                .ok()
                .or_else(|| (value < 0).then_some(i64::MIN)),
            End::NegInf => Some(i64::MIN),
        };
        Self { lower, upper }
    }

    /// the smallest interval holding each of `ends`
    fn spanning(ends: [End; 4]) -> Self {
        let lower = ends.iter().copied().min().unwrap_or(End::NegInf);
        let upper = ends.iter().copied().max().unwrap_or(End::PosInf);
        Self::from_ends(lower, upper)
    }

    fn holds_zero(self) -> bool {
        self.contains_value(0)
    }

    /// the values `left op right` can have, for every value of each operand
    pub(crate) fn binary_op(self, op: ast::Operator, other: Self) -> IntervalArithmetic {
        let (lower, upper) = (self.lower_end(), self.upper_end());
        let (other_lower, other_upper) = (other.lower_end(), other.upper_end());
        let interval = match op {
            ast::Operator::Add => Self::from_ends(
                End::lower_sum(lower, other_lower),
                End::upper_sum(upper, other_upper),
            ),
            ast::Operator::Sub => Self::from_ends(
                End::lower_sum(lower, other_upper.negated()),
                End::upper_sum(upper, other_lower.negated()),
            ),
            ast::Operator::Mult => Self::spanning([
                lower.times(other_lower),
                lower.times(other_upper),
                upper.times(other_lower),
                upper.times(other_upper),
            ]),
            ast::Operator::FloorDiv | ast::Operator::Mod if other.holds_zero() => {
                return IntervalArithmetic::AnyInt;
            }
            ast::Operator::FloorDiv => {
                let corners = [
                    lower.floor_div(other_lower),
                    lower.floor_div(other_upper),
                    upper.floor_div(other_lower),
                    upper.floor_div(other_upper),
                ];
                let [Some(a), Some(b), Some(c), Some(d)] = corners else {
                    return IntervalArithmetic::AnyInt;
                };
                Self::spanning([a, b, c, d])
            }
            ast::Operator::Mod => self.modulo(other),
            ast::Operator::Div
            | ast::Operator::Pow
            | ast::Operator::MatMult
            | ast::Operator::LShift
            | ast::Operator::RShift
            | ast::Operator::BitOr
            | ast::Operator::BitXor
            | ast::Operator::BitAnd
            | ast::Operator::Coalesce
            | ast::Operator::Result => return IntervalArithmetic::NotFolded,
        };
        IntervalArithmetic::Interval(interval)
    }

    /// `self % other`, for an `other` that excludes 0. python's result has the divisor's sign and
    /// is smaller than it in magnitude, and a dividend inside one period of a one-value divisor
    /// keeps its shape, shifted
    fn modulo(self, other: Self) -> Self {
        if other.is_single()
            && let Some(divisor) = other.lower
            && let (Some(lower), Some(upper)) = (self.lower, self.upper)
        {
            let divisor = i128::from(divisor);
            let (lower, upper) = (i128::from(lower), i128::from(upper));
            if let Some(period) = floor_div(lower, divisor)
                && floor_div(upper, divisor) == Some(period)
            {
                let shift = period * divisor;
                return Self::from_ends(End::Finite(lower - shift), End::Finite(upper - shift));
            }
        }
        if wide_lower(other.lower) > 0 {
            Self::from_ends(End::Finite(0), other.upper_end().plus(-1))
        } else {
            Self::from_ends(other.lower_end().plus(1), End::Finite(0))
        }
    }

    /// the values `op self` can have, or `None` for an operator that is not folded
    pub(crate) fn unary_op(self, op: ast::UnaryOp) -> Option<Self> {
        let (lower, upper) = (self.lower_end(), self.upper_end());
        match op {
            ast::UnaryOp::UAdd => Some(self),
            ast::UnaryOp::USub => Some(Self::from_ends(upper.negated(), lower.negated())),
            ast::UnaryOp::Invert => Some(Self::from_ends(
                upper.negated().plus(-1),
                lower.negated().plus(-1),
            )),
            ast::UnaryOp::Not
            | ast::UnaryOp::Optional
            | ast::UnaryOp::Propagate
            | ast::UnaryOp::Force
            | ast::UnaryOp::ChainedForce => None,
        }
    }

    /// whether `self op other` holds for every pair of values (`AlwaysTrue`), for none
    /// (`AlwaysFalse`), or for some. `None` for an operator that is not a rich comparison
    pub(crate) fn compare(self, op: ast::CmpOp, other: Self) -> Option<Truthiness> {
        let (lower, upper) = (wide_lower(self.lower), wide_upper(self.upper));
        let (other_lower, other_upper) = (wide_lower(other.lower), wide_upper(other.upper));
        let (always, never) = match op {
            ast::CmpOp::Lt => (upper < other_lower, lower >= other_upper),
            ast::CmpOp::LtE => (upper <= other_lower, lower > other_upper),
            ast::CmpOp::Gt => (lower > other_upper, upper <= other_lower),
            ast::CmpOp::GtE => (lower >= other_upper, upper < other_lower),
            ast::CmpOp::Eq => (self.is_single() && self == other, !self.overlaps(other)),
            ast::CmpOp::NotEq => (!self.overlaps(other), self.is_single() && self == other),
            ast::CmpOp::Is | ast::CmpOp::IsNot | ast::CmpOp::In | ast::CmpOp::NotIn => {
                return None;
            }
        };
        Some(if always {
            Truthiness::AlwaysTrue
        } else if never {
            Truthiness::AlwaysFalse
        } else {
            Truthiness::Ambiguous
        })
    }
}

/// what an arithmetic operation on intervals gives
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum IntervalArithmetic {
    /// every value the operation can give
    Interval(IntInterval),
    /// any int: the divisor may be 0, which raises, so no value bounds what a successful
    /// division gives
    AnyInt,
    /// the operation is not folded on intervals
    NotFolded,
}

/// an end of an interval in arithmetic: a value, or past every value on one side. the values come
/// from `i64` ends, so a sum, product or quotient of two of them fits in `i128`
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum End {
    NegInf,
    Finite(i128),
    PosInf,
}

impl End {
    fn finite(value: i64) -> Self {
        Self::Finite(i128::from(value))
    }

    fn signum(self) -> i128 {
        match self {
            End::NegInf => -1,
            End::Finite(value) => value.signum(),
            End::PosInf => 1,
        }
    }

    fn infinite(signum: i128) -> Self {
        if signum < 0 { End::NegInf } else { End::PosInf }
    }

    pub(crate) fn negated(self) -> Self {
        match self {
            End::NegInf => End::PosInf,
            End::Finite(value) => End::Finite(-value),
            End::PosInf => End::NegInf,
        }
    }

    pub(crate) fn plus(self, value: i128) -> Self {
        match self {
            End::Finite(end) => End::Finite(end + value),
            infinite => infinite,
        }
    }

    /// the sum of two lower ends, neither of which is `PosInf`
    pub(crate) fn lower_sum(self, other: Self) -> Self {
        match (self, other) {
            (End::Finite(left), End::Finite(right)) => End::Finite(left + right),
            _ => End::NegInf,
        }
    }

    /// the sum of two upper ends, neither of which is `NegInf`
    pub(crate) fn upper_sum(self, other: Self) -> Self {
        match (self, other) {
            (End::Finite(left), End::Finite(right)) => End::Finite(left + right),
            _ => End::PosInf,
        }
    }

    /// the product, where `0 × ±∞` is 0
    fn times(self, other: Self) -> Self {
        match (self, other) {
            (End::Finite(left), End::Finite(right)) => End::Finite(left * right),
            (End::Finite(0), _) | (_, End::Finite(0)) => End::Finite(0),
            _ => End::infinite(self.signum() * other.signum()),
        }
    }

    /// python's floor division by a divisor that is not 0, extended to the ends.
    ///
    /// a finite dividend over an infinite divisor is the limit, 0 or -1 by the signs. an infinite
    /// dividend is infinite with the sign of the quotient, whatever the divisor: only the corner
    /// with the finite divisor end nearest 0 decides that end of the result, and the corners with
    /// both ends infinite never bound the result more tightly than it
    ///
    /// `None` for a divisor of 0
    fn floor_div(self, divisor: Self) -> Option<Self> {
        Some(match (self, divisor) {
            (_, End::Finite(0)) => return None,
            (End::Finite(dividend), End::Finite(divisor)) => {
                End::Finite(floor_div(dividend, divisor)?)
            }
            (End::Finite(dividend), End::PosInf) => End::Finite(if dividend >= 0 { 0 } else { -1 }),
            (End::Finite(dividend), End::NegInf) => End::Finite(if dividend > 0 { -1 } else { 0 }),
            (infinite, divisor) => End::infinite(infinite.signum() * divisor.signum()),
        })
    }
}

/// python's `//` on two values, or `None` for a divisor of 0
fn floor_div(dividend: i128, divisor: i128) -> Option<i128> {
    let quotient = dividend.checked_div(divisor)?;
    if dividend % divisor != 0 && (dividend < 0) != (divisor < 0) {
        Some(quotient - 1)
    } else {
        Some(quotient)
    }
}

/// a set of int literals and ranges in one canonical form: no two members overlap, a range touches
/// no other member, and a literal may touch another literal. so
/// `LiteralRange[0, 5] | LiteralRange[5, 9]` is held as `LiteralRange[0, 9]`, `LiteralRange[0, 5] | Literal[5]` as
/// `LiteralRange[0, 6]`, and `Literal[0, 1]` as written
///
/// the members are a function of the literals and ranges inserted, whatever their order: a
/// member is a range exactly when a range was inserted somewhere in the run of touching values
/// it spans. each member keeps the earliest position among the insertions it holds, so that the
/// members can be listed in the order they came in
///
/// the members are kept sorted in a double-ended queue, so that adding a member below or above
/// every other is as cheap as a lookup. a union is rebuilt from its members in the order they
/// came in, which may be largest first or smallest first
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct IntervalSet {
    /// sorted by their lower ends
    members: VecDeque<PlacedInterval>,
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
    fn is_empty(&self) -> bool {
        self.members.is_empty()
    }

    fn len(&self) -> usize {
        self.members.len()
    }

    pub(crate) fn intervals(&self) -> impl Iterator<Item = IntInterval> + '_ {
        self.members.iter().map(|member| member.interval)
    }

    /// the index of the first member reaching `lower` or past it
    fn first_reaching(&self, lower: i128) -> usize {
        self.members
            .partition_point(|member| member.wide_upper() < lower)
    }

    /// the members sharing a value with the values from `lower` to `upper`, in order
    fn overlapping(&self, lower: i128, upper: i128) -> impl Iterator<Item = PlacedInterval> + '_ {
        self.members
            .range(self.first_reaching(lower)..)
            .copied()
            .take_while(move |member| member.wide_lower() <= upper)
    }

    /// add the values of `interval`, a literal when it holds one value and a range otherwise.
    /// `removed` is told of each member the insertion replaces. the member it adds is returned,
    /// or `None` when a member already held `interval`'s values
    fn insert_with(
        &mut self,
        interval: IntInterval,
        position: usize,
        mut removed: impl FnMut(IntInterval),
    ) -> Option<IntInterval> {
        let (lower, upper) = (wide_lower(interval.lower), wide_upper(interval.upper));
        // a union is rebuilt by adding its members in order, so most insertions land below or
        // above every member without touching one
        let placed = PlacedInterval { interval, position };
        if self
            .members
            .back()
            .is_none_or(|last| last.wide_upper() < lower.saturating_sub(1))
        {
            self.members.push_back(placed);
            return Some(interval);
        }
        if self
            .members
            .front()
            .is_some_and(|first| upper.saturating_add(1) < first.wide_lower())
        {
            self.members.push_front(placed);
            return Some(interval);
        }
        // the members overlapping or touching `interval` are a contiguous run from here
        let start = self.first_reaching(lower.saturating_sub(1));
        let run = self
            .members
            .range(start..)
            .take_while(|member| member.wide_lower() <= upper.saturating_add(1))
            .count();
        let neighbours = start..start + run;

        if interval.is_single() {
            if let Some(index) = neighbours
                .clone()
                .find(|&index| self.members[index].interval.contains(interval))
            {
                let member = &mut self.members[index];
                member.position = member.position.min(position);
                return None;
            }
            // two literals do not merge with each other
            if self
                .members
                .range(neighbours.clone())
                .all(|member| member.interval.is_single())
            {
                let at = start
                    + self
                        .members
                        .range(neighbours)
                        .take_while(|member| member.wide_lower() < lower)
                        .count();
                self.members.insert(at, placed);
                return Some(interval);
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
            } else if let Some(previous) = first
                .checked_sub(1)
                .and_then(|index| self.members.get(index))
                && previous.wide_upper() >= merged_lower.saturating_sub(1)
            {
                first -= 1;
                *previous
            } else {
                break;
            };
            merged_lower = merged_lower.min(absorbed.wide_lower());
            merged_upper = merged_upper.max(absorbed.wide_upper());
            merged_position = merged_position.min(absorbed.position);
        }
        for absorbed in self.members.drain(first..end) {
            removed(absorbed.interval);
        }
        let merged = IntInterval {
            lower: narrow_end(merged_lower),
            upper: narrow_end(merged_upper),
        };
        self.members.insert(
            first,
            PlacedInterval {
                interval: merged,
                position: merged_position,
            },
        );
        Some(merged)
    }

    /// add the values of `interval`, a literal when it holds one value and a range otherwise
    pub(crate) fn insert(&mut self, interval: IntInterval, position: usize) {
        self.insert_with(interval, position, |_| {});
    }

    /// the values both sets hold. a piece is a literal when it holds one value
    pub(crate) fn overlap(&self, other: &Self) -> Self {
        let mut overlap = Self::default();
        for member in &self.members {
            for candidate in other.overlapping(member.wide_lower(), member.wide_upper()) {
                if let Some(piece) = member.interval.intersection(candidate.interval) {
                    overlap.insert(piece, member.position.min(candidate.position));
                }
            }
        }
        overlap
    }

    /// the earliest position of a member sharing a value with `interval`
    fn earliest_overlapping(&self, interval: IntInterval) -> Option<usize> {
        self.overlapping(wide_lower(interval.lower), wide_upper(interval.upper))
            .map(|member| member.position)
            .min()
    }

    /// call `piece` with each piece of `interval` that no member holds, as
    /// [`IntInterval::uncovered_by`] gives them
    fn for_each_uncovered(&self, interval: IntInterval, mut piece: impl FnMut(IntInterval)) {
        let (lower, upper) = (wide_lower(interval.lower), wide_upper(interval.upper));
        let mut cursor = lower;
        for cover in self.overlapping(lower, upper) {
            if cover.wide_lower() > cursor {
                piece(IntInterval::from_wide_clamped(
                    cursor,
                    cover.wide_lower() - 1,
                ));
            }
            if cover.wide_upper() >= upper {
                return;
            }
            cursor = cursor.max(cover.wide_upper() + 1);
        }
        piece(IntInterval::from_wide_clamped(cursor, upper));
    }

    /// how many pieces of `interval` no member holds
    fn uncovered_count(&self, interval: IntInterval) -> usize {
        let mut count = 0;
        self.for_each_uncovered(interval, |_| count += 1);
        count
    }

    /// the pieces of the members that `cut` holds none of, each with its member's position
    fn without(&self, cut: &Self) -> Vec<PlacedInterval> {
        let mut pieces = Vec::with_capacity(self.members.len());
        for member in &self.members {
            cut.for_each_uncovered(member.interval, |interval| {
                pieces.push(PlacedInterval {
                    interval,
                    position: member.position,
                });
            });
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
/// to a promotable `LiteralRange[0, 10]` gives an unpromotable `Literal[3]` and a promotable
/// `LiteralRange[0, 3] | LiteralRange[4, 10]`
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
    /// how many pieces the promotable members fall into once the unpromotable values are cut out
    /// of them. the union builder asks for the member count before every insertion, so the count
    /// is kept up to date as the sets change rather than taken from scratch
    promotable_pieces: usize,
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
            let (cut, pieces) = (&self.unpromotable, &mut self.promotable_pieces);
            let added = self.promotable.insert_with(interval, position, |removed| {
                *pieces -= cut.uncovered_count(removed);
            });
            if let Some(added) = added {
                self.promotable_pieces += self.unpromotable.uncovered_count(added);
            }
        } else if self.promotable.is_empty() {
            self.unpromotable.insert(interval, position);
        } else {
            // a value also added as promotable keeps the place it was first added in
            let position = self
                .promotable
                .earliest_overlapping(interval)
                .map_or(position, |earlier| earlier.min(position));
            // the cut changes only on `interval`'s values, so only a promotable member holding
            // some of them can fall into a different number of pieces
            let overlapping_pieces = |set: &Self| -> usize {
                set.promotable
                    .overlapping(wide_lower(interval.lower), wide_upper(interval.upper))
                    .map(|member| set.unpromotable.uncovered_count(member.interval))
                    .sum()
            };
            let before = overlapping_pieces(self);
            self.unpromotable.insert(interval, position);
            self.promotable_pieces = self.promotable_pieces - before + overlapping_pieces(self);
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
        if let Some(member) = self.unpromotable.members.front() {
            return Some((member.interval, false));
        }
        self.promotable
            .members
            .front()
            .map(|member| (member.interval, true))
    }

    pub(crate) fn member_count(&self) -> usize {
        self.unpromotable.len() + self.promotable_pieces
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

/// basedpython: a union's elements with its int literals and ranges merged as one [`IntervalSet`]
/// merges them, whatever their promotability, since promotability is not displayed. so an
/// unpromotable `Literal[3]` between the promotable pieces `LiteralRange[0, 3]` and
/// `LiteralRange[4, 10]` is shown as `LiteralRange[0, 10]`, while `Literal[0, 1]` is shown as
/// written. a merged range takes the place of the earliest element it holds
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

/// basedpython: the int literals and ranges anywhere in a fixed-point iteration's previous type,
/// which say which ends of the ranges in the next type are stable. any other closed end is
/// growing
///
/// a range end is stable when a range of the previous type has that end on that side. an int
/// literal of the previous type counts as a range of one value, but only for a range that holds no
/// range of the previous type, as one formed out of literals at the union limit does:
///
/// ```python
/// i = 0
/// while cond():
///     i += 1
/// ```
///
/// gives `Literal[0, 1, 2, 3, 4]`, then the range `LiteralRange[0, 6]`, whose lower end is the
/// literal 0 and stays. a literal is never widened, so a loop can put a new one just past a range
/// in every round, and a range that takes it in on the next round would have its end kept by a
/// literal that was itself new: `LiteralRange[None, 8] | Literal[9]` becomes
/// `LiteralRange[None, 10] | Literal[11]`, then `LiteralRange[None, 12] | Literal[13]`, and the
/// rounds never settle. a range that holds a range of the previous round has grown out of it, so
/// only the ends of the previous round's ranges keep its ends, and every closed end left is one of
/// those
#[derive(Clone, Debug, Default, PartialEq, Eq, get_size2::GetSize)]
pub(crate) struct StableEnds {
    /// the ranges of the previous type, each holding at least two values, without repeats
    ranges: Box<[IntInterval]>,
    /// the lower ends of `ranges`, sorted and without repeats
    range_lowers: Box<[i64]>,
    /// the upper ends of `ranges`, sorted and without repeats
    range_uppers: Box<[i64]>,
    /// the values of the int literals of the previous type, sorted and without repeats
    literals: Box<[i64]>,
}

impl StableEnds {
    pub(crate) fn of<'db>(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        previous: Type<'db>,
    ) -> Self {
        let found = RefCell::new((Vec::new(), Vec::new()));
        any_over_type(db, env, previous, false, |ty| {
            if let Some(interval) = IntInterval::of_type(db, ty) {
                let (ranges, literals) = &mut *found.borrow_mut();
                match interval.lower.filter(|_| interval.is_single()) {
                    Some(value) => literals.push(value),
                    None => ranges.push(interval),
                }
            }
            false
        });
        let (mut ranges, mut literals) = found.into_inner();
        ranges.sort_unstable_by_key(|range| (range.lower, range.upper));
        ranges.dedup();
        literals.sort_unstable();
        literals.dedup();
        let mut range_lowers: Vec<i64> = ranges.iter().filter_map(|range| range.lower).collect();
        let mut range_uppers: Vec<i64> = ranges.iter().filter_map(|range| range.upper).collect();
        for ends in [&mut range_lowers, &mut range_uppers] {
            ends.sort_unstable();
            ends.dedup();
        }
        Self {
            ranges: ranges.into_boxed_slice(),
            range_lowers: range_lowers.into_boxed_slice(),
            range_uppers: range_uppers.into_boxed_slice(),
            literals: literals.into_boxed_slice(),
        }
    }

    /// whether each end of `interval`, lower then upper, is stable. an open end is
    fn stability(&self, interval: IntInterval) -> (bool, bool) {
        let grew_out_of_a_range = self.ranges.iter().any(|range| interval.contains(*range));
        let stable = |end: Option<i64>, range_ends: &[i64]| {
            end.is_none_or(|end| {
                range_ends.binary_search(&end).is_ok()
                    || (!grew_out_of_a_range && self.literals.binary_search(&end).is_ok())
            })
        };
        (
            stable(interval.lower, &self.range_lowers),
            stable(interval.upper, &self.range_uppers),
        )
    }

    /// whether `ty` is a range with an end that is not stable. an int literal is never growing,
    /// even one the previous round did not hold: it is never widened, so a literal that appears
    /// in a later round leaves the type as precise as it was
    fn is_growing_range(&self, db: &dyn Db, ty: Type<'_>) -> bool {
        IntInterval::of_type(db, ty).is_some_and(|interval| {
            !interval.is_single() && self.stability(interval) != (true, true)
        })
    }

    /// whether a range with a growing end sits anywhere in `ty`
    pub(crate) fn holds_growing_range<'db>(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        ty: Type<'db>,
    ) -> bool {
        any_over_type(db, env, ty, false, |ty| self.is_growing_range(db, ty))
    }
}

/// basedpython: the loop widening of the ranges in a fixed-point iteration's type, given the ends
/// that are stable. each growing range is made larger where it sits so that the whole type grows:
/// in a covariant position its growing ends open, in a contravariant one (under a negation, in a
/// callable's parameter) it is replaced by `Never`. [`TypeMapping::flip`] swaps the two, so the
/// position composes along the path from the root. an invariant type argument holding a growing
/// range is replaced by the widened `Unknown` (see `Specialization::apply_type_mapping_impl`)
///
/// [`TypeMapping::flip`]: crate::types::TypeMapping
#[derive(Copy, Clone, Debug, PartialEq, Eq, get_size2::GetSize)]
pub struct RangeWidening<'a> {
    stable: &'a StableEnds,
    contravariant: bool,
}

impl<'a> RangeWidening<'a> {
    pub(crate) fn new(stable: &'a StableEnds) -> Self {
        Self {
            stable,
            contravariant: false,
        }
    }

    pub(crate) fn flipped(self) -> Self {
        Self {
            contravariant: !self.contravariant,
            ..self
        }
    }

    pub(crate) const fn is_contravariant(self) -> bool {
        self.contravariant
    }

    pub(crate) fn holds_growing_range<'db>(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        ty: Type<'db>,
    ) -> bool {
        self.stable.holds_growing_range(db, env, ty)
    }

    /// `literal`, widened when it is a range with a growing end
    pub(crate) fn widen_literal<'db>(
        self,
        db: &'db dyn Db,
        literal: LiteralValueType<'db>,
    ) -> Type<'db> {
        let LiteralValueTypeKind::IntRange(range) = literal.kind() else {
            return Type::LiteralValue(literal);
        };
        let interval = range.interval(db);
        let (lower_stable, upper_stable) = self.stable.stability(interval);
        if lower_stable && upper_stable {
            return Type::LiteralValue(literal);
        }
        if self.contravariant {
            return Type::Never;
        }
        let opened = IntInterval {
            lower: interval.lower.filter(|_| lower_stable),
            upper: interval.upper.filter(|_| upper_stable),
        };
        Type::LiteralValue(
            opened
                .to_literal(db, literal.is_promotable())
                .with_recursively_defined(literal.recursively_defined()),
        )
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
    use super::{IntInterval, IntSet, IntervalArithmetic, IntervalSet};
    use crate::db::tests::setup_db;
    use crate::types::signatures::{Parameter, Parameters, Signature};
    use crate::types::{IntersectionBuilder, KnownClass, Type, UnionType};
    use itertools::Itertools;
    use ruff_python_ast as ast;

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
        assert_eq!(kept.display(&db, &env).to_string(), "LiteralRange[0, 10]");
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
            let set = insert_all(&permutation);
            assert_eq!(sorted_members(&set), expected);
            assert_eq!(set.member_count(), expected.len());
        }
    }

    /// the member count is kept up to date as values are inserted, and is the number of members
    /// listed after every insertion
    #[test]
    fn int_set_member_count_follows_every_insertion() {
        let single = IntInterval::single;
        let insertions = [
            (interval(Some(0), Some(20)), true),
            (single(3), false),
            (single(5), false),
            (single(4), false),
            (interval(Some(10), Some(12)), false),
            (interval(Some(18), Some(30)), true),
            (interval(Some(25), None), false),
            (single(-1), true),
            (interval(None, Some(-3)), false),
            (interval(Some(-2), Some(2)), false),
            (single(21), false),
        ];
        for permutation in insertions.iter().copied().permutations(5) {
            let mut set = IntSet::default();
            for (interval, promotable) in permutation {
                set.insert(interval, promotable);
                assert_eq!(set.member_count(), set.members().len(), "{set:?}");
            }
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
    fn arithmetic_on_open_ends() {
        let positive = interval(Some(1), None);
        let negative = interval(None, Some(-1));
        let dividend = interval(Some(-3), Some(9));
        let folded = |left: IntInterval, op, right: IntInterval| match left.binary_op(op, right) {
            IntervalArithmetic::Interval(interval) => Some(interval),
            IntervalArithmetic::AnyInt | IntervalArithmetic::NotFolded => None,
        };
        // a finite dividend over an open divisor end is 0 or -1
        assert_eq!(
            folded(dividend, ast::Operator::FloorDiv, positive),
            Some(interval(Some(-3), Some(9)))
        );
        assert_eq!(
            folded(dividend, ast::Operator::FloorDiv, negative),
            Some(interval(Some(-9), Some(3)))
        );
        // an open dividend end stays open with the sign of the quotient
        assert_eq!(
            folded(positive, ast::Operator::FloorDiv, negative),
            Some(interval(None, Some(-1)))
        );
        assert_eq!(
            folded(negative, ast::Operator::Mult, negative),
            Some(interval(Some(1), None))
        );
        assert_eq!(
            folded(positive, ast::Operator::Mult, IntInterval::single(0)),
            Some(IntInterval::single(0))
        );
        assert_eq!(
            dividend.binary_op(ast::Operator::Mod, interval(Some(-1), Some(1))),
            IntervalArithmetic::AnyInt
        );
        assert_eq!(
            dividend.binary_op(ast::Operator::Pow, positive),
            IntervalArithmetic::NotFolded
        );
    }

    /// python's result of an operator on two values, or `None` where it raises
    type PythonOperation = fn(i64, i64) -> Option<i64>;

    /// python's `//`, or `None` for a divisor of 0
    fn python_floor_div(dividend: i64, divisor: i64) -> Option<i64> {
        (divisor != 0).then(|| {
            dividend.div_euclid(divisor)
                - i64::from(dividend.rem_euclid(divisor) != 0 && divisor < 0)
        })
    }

    /// python's `%`, or `None` for a divisor of 0
    fn python_modulo(dividend: i64, divisor: i64) -> Option<i64> {
        python_floor_div(dividend, divisor).map(|quotient| dividend - divisor * quotient)
    }

    /// every closed interval between -4 and 4 holds every value of the operation on its values,
    /// and for every operator but `%` it is the smallest interval that does
    #[test]
    fn arithmetic_matches_python_on_every_pair() {
        assert_eq!(python_floor_div(-7, 2), Some(-4));
        assert_eq!(python_floor_div(7, -2), Some(-4));
        assert_eq!(python_modulo(-7, 2), Some(1));
        assert_eq!(python_modulo(7, -2), Some(-1));

        let operators: [(ast::Operator, PythonOperation); 5] = [
            (ast::Operator::Add, |left, right| Some(left + right)),
            (ast::Operator::Sub, |left, right| Some(left - right)),
            (ast::Operator::Mult, |left, right| Some(left * right)),
            (ast::Operator::FloorDiv, python_floor_div),
            (ast::Operator::Mod, python_modulo),
        ];
        let intervals: Vec<IntInterval> = (-4..=4)
            .flat_map(|lower| (lower..=4).map(move |upper| interval(Some(lower), Some(upper))))
            .collect();
        for &left in &intervals {
            for &right in &intervals {
                for (op, apply) in operators {
                    let values: Vec<i64> = (left.lower.unwrap_or(0)..=left.upper.unwrap_or(0))
                        .cartesian_product(right.lower.unwrap_or(0)..=right.upper.unwrap_or(0))
                        .filter_map(|(left, right)| apply(left, right))
                        .collect();
                    let folded = left.binary_op(op, right);
                    if right.contains_value(0)
                        && matches!(op, ast::Operator::FloorDiv | ast::Operator::Mod)
                    {
                        assert_eq!(folded, IntervalArithmetic::AnyInt);
                        continue;
                    }
                    let IntervalArithmetic::Interval(result) = folded else {
                        panic!("{left:?} {op:?} {right:?} is not folded");
                    };
                    for value in &values {
                        assert!(
                            result.contains_value(*value),
                            "{left:?} {op:?} {right:?} gives {value}, outside {result:?}"
                        );
                    }
                    if op != ast::Operator::Mod {
                        let smallest =
                            interval(values.iter().copied().min(), values.iter().copied().max());
                        assert_eq!(result, smallest, "{left:?} {op:?} {right:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn widening_opens_growing_ends_in_covariant_positions() {
        let db = setup_db();
        let env = db.program_environment();
        let range = |lower, upper| interval(lower, upper).to_type(&db, true);
        let previous = UnionType::from_elements(&db, &env, (0..5).map(Type::int_literal));
        let tuple = |element| Type::heterogeneous_tuple(&db, &env, [element]);

        assert_eq!(
            range(Some(0), Some(5)).widen_growing_ranges(&db, &env, previous),
            range(Some(0), None)
        );
        assert_eq!(
            range(Some(-1), Some(4)).widen_growing_ranges(&db, &env, previous),
            range(None, Some(4))
        );
        // ends that were ends of a literal before stay put
        assert_eq!(
            range(Some(0), Some(4)).widen_growing_ranges(&db, &env, previous),
            range(Some(0), Some(4))
        );
        assert_eq!(
            tuple(range(Some(0), Some(5))).widen_growing_ranges(&db, &env, tuple(previous)),
            tuple(range(Some(0), None))
        );
    }

    #[test]
    fn widening_keeps_the_ends_of_a_grown_range_only_where_a_range_had_them() {
        let db = setup_db();
        let env = db.program_environment();
        let range = |lower, upper| interval(lower, upper).to_type(&db, true);
        let union = |left, right| UnionType::from_elements(&db, &env, [left, right]);

        // `LiteralRange[None, 8] | Literal[9]` grows into `LiteralRange[None, 10]`, whose upper end
        // is only the end of the literal it took in
        assert_eq!(
            range(None, Some(9)).widen_growing_ranges(
                &db,
                &env,
                union(range(None, Some(7)), Type::int_literal(9))
            ),
            range(None, None)
        );
        // the lower end is an end of the range it grew out of, and stays
        assert_eq!(
            range(Some(0), Some(9)).widen_growing_ranges(
                &db,
                &env,
                union(range(Some(0), Some(4)), Type::int_literal(9))
            ),
            range(Some(0), None)
        );
    }

    #[test]
    fn widening_gives_up_a_growing_range_in_a_contravariant_position() {
        let db = setup_db();
        let env = db.program_environment();
        let int = KnownClass::Int.to_instance(&db, &env);
        let without = |upper| {
            IntersectionBuilder::new(&db, &env)
                .add_positive(int)
                .add_negative(interval(Some(0), Some(upper)).to_type(&db, true))
                .build()
        };
        assert_eq!(without(5).widen_growing_ranges(&db, &env, without(4)), int);
        assert_eq!(
            without(4).widen_growing_ranges(&db, &env, without(4)),
            without(4)
        );

        // a negation inside a callable's parameter is a covariant position again
        let callable = |parameter| {
            Type::single_callable(
                &db,
                Signature::new(
                    Parameters::standard([
                        Parameter::positional_only(None).with_annotated_type(parameter)
                    ]),
                    Type::none(&db, &env),
                ),
            )
        };
        let widened = callable(
            IntersectionBuilder::new(&db, &env)
                .add_positive(int)
                .add_negative(interval(Some(0), None).to_type(&db, true))
                .build(),
        );
        assert_eq!(
            callable(without(5)).widen_growing_ranges(&db, &env, callable(without(4))),
            widened
        );
        assert_eq!(
            callable(interval(Some(0), Some(5)).to_type(&db, true)).widen_growing_ranges(
                &db,
                &env,
                callable(interval(Some(0), Some(4)).to_type(&db, true))
            ),
            callable(Type::Never)
        );
    }

    #[test]
    fn widening_gives_up_an_invariant_argument_holding_a_growing_range() {
        let db = setup_db();
        let env = db.program_environment();
        let list = |element| KnownClass::List.to_specialized_instance(&db, &env, vec![element]);
        let range = |upper| interval(Some(0), Some(upper)).to_type(&db, true);
        let widened = list(range(5)).widen_growing_ranges(&db, &env, list(range(4)));
        assert_eq!(widened.display(&db, &env).to_string(), "list[Unknown]");
        assert_eq!(
            list(range(4)).widen_growing_ranges(&db, &env, list(range(4))),
            list(range(4))
        );
    }

    /// a literal is never widened, so one that a later round adds leaves the type as precise
    /// as it was, and an invariant argument holding it is kept
    #[test]
    fn widening_keeps_an_invariant_argument_holding_a_new_literal() {
        let db = setup_db();
        let env = db.program_environment();
        let list = |element| KnownClass::List.to_specialized_instance(&db, &env, vec![element]);
        let zero = list(Type::int_literal(0));
        let current = UnionType::from_elements(&db, &env, [zero, list(Type::int_literal(1))]);
        assert_eq!(current.widen_growing_ranges(&db, &env, zero), current);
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
