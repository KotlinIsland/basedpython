//! basedpython: narrowing by an ordering comparison (`<`, `<=`, `>`, `>=`) whose other side is an
//! int set: int literals, bool literals and ranges
//!
//! ```py
//! from ty_extensions import LiteralRange
//!
//! def f(x: LiteralRange[0, 100], n: int):
//!     if x > 9:
//!         reveal_type(x)  # revealed: LiteralRange[10, 100]
//!     if n > 9:
//!         reveal_type(n)  # revealed: int & ~LiteralRange[None, 10]
//! ```
//!
//! against a set rather than one value, a branch keeps what is true for some value of it: in
//! `x > y`, the branch has `x > min(y)`. the values it rules out are the *excluded* set, an
//! interval. an exact int in it never satisfies the comparison, since `int`'s own comparison is
//! the one that runs, so removing it from any type is sound. each member of the narrowed type
//! says how much of that it takes:
//!
//! - an int literal or range is exact, and loses the excluded values
//! - a bool literal is dropped when its value is excluded
//! - `int`, `final int` and a type variable bound or constrained to `int` may hold a value that is
//!   not an exact int (a subclass instance, which may override the comparison, or `True`), so
//!   they are intersected with the negated excluded set, `int & ~LiteralRange[None, 10]`, which
//!   keeps every such value
//! - any other member is left alone

use std::slice;

use ruff_python_ast as ast;
use ruff_python_ast::helpers::TypeModifier;

use crate::types::int_range::IntInterval;
use crate::types::{
    IntersectionBuilder, KnownClass, Type, TypeVarBoundOrConstraints, UnionBuilder,
};
use crate::{Db, ProgramEnvironment};

/// the exact ints that cannot satisfy `subject op other` for any value of `other`, `op` being an
/// ordering operator already negated for the branch, or `None` when it rules nothing out
pub(super) fn excluded_by_ordering(
    db: &dyn Db,
    op: ast::CmpOp,
    other: Type<'_>,
) -> Option<IntInterval> {
    let other = int_set_hull(db, other)?;
    match op {
        // `subject < y` for some `y` is `subject < max(y)`
        ast::CmpOp::Lt => IntInterval::new(Some(other.upper()?), None),
        ast::CmpOp::LtE => IntInterval::new(Some(other.upper()?.checked_add(1)?), None),
        // `subject > y` for some `y` is `subject > min(y)`
        ast::CmpOp::Gt => IntInterval::new(None, Some(other.lower()?)),
        ast::CmpOp::GtE => IntInterval::new(None, Some(other.lower()?.checked_sub(1)?)),
        _ => None,
    }
}

/// `subject` without the exact ints of `excluded`, an int literal or range, in each member that
/// an ordering comparison narrows
pub(super) fn narrow_by_ordering<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    subject: Type<'db>,
    excluded: Type<'db>,
) -> Type<'db> {
    let Some(interval) = IntInterval::of_type(db, excluded) else {
        return subject;
    };
    let narrowing = OrderingNarrowing {
        db,
        env,
        excluded: interval,
        excluded_type: excluded,
    };
    match subject.resolve_type_alias(db) {
        Type::Union(union) => union.map(db, env, |member| {
            narrowing.narrow(*member).unwrap_or(*member)
        }),
        member => narrowing.narrow(member).unwrap_or(subject),
    }
}

/// the smallest interval holding every value of `ty`, when it is made of int literals, bool
/// literals (as their values) and ranges
fn int_set_hull(db: &dyn Db, ty: Type<'_>) -> Option<IntInterval> {
    let ty = ty.resolve_type_alias(db);
    let members = match &ty {
        Type::Union(union) => union.elements(db),
        other => slice::from_ref(other),
    };
    members
        .iter()
        .map(|member| match member {
            Type::LiteralValue(literal) => IntInterval::of_operand(db, *literal),
            _ => None,
        })
        .reduce(|left, right| Some(left?.hull(right?)))
        .flatten()
}

struct OrderingNarrowing<'a, 'db> {
    db: &'db dyn Db,
    env: &'a ProgramEnvironment<'db>,
    excluded: IntInterval,
    excluded_type: Type<'db>,
}

impl<'db> OrderingNarrowing<'_, 'db> {
    /// the narrowed member, or `None` when it is left alone
    fn narrow(&self, member: Type<'db>) -> Option<Type<'db>> {
        let db = self.db;
        match member {
            Type::LiteralValue(literal) => {
                if let Some(value) = literal.as_bool() {
                    Some(if self.excluded.contains_value(i64::from(value)) {
                        Type::Never
                    } else {
                        member
                    })
                } else if IntInterval::of_literal(db, literal).is_some() {
                    Some(self.without_excluded(member))
                } else {
                    None
                }
            }
            Type::NominalInstance(instance) if instance.has_known_class(db, KnownClass::Bool) => {
                let mut builder = UnionBuilder::new(db, self.env);
                for value in [false, true] {
                    builder = builder.add(
                        self.narrow(Type::bool_literal(value))
                            .unwrap_or(Type::Never),
                    );
                }
                Some(builder.build())
            }
            Type::Intersection(intersection) => {
                let mut narrowed_any = false;
                let narrowed = intersection.map_positive(db, self.env, |positive| {
                    if let Some(narrowed) = self.narrow(*positive) {
                        narrowed_any = true;
                        narrowed
                    } else {
                        *positive
                    }
                });
                narrowed_any.then_some(narrowed)
            }
            _ if self.is_inexact_int(member) => Some(self.without_excluded(member)),
            _ => None,
        }
    }

    /// whether `ty` is `int`, `final int` or a type variable bound or constrained to `int`: a type
    /// whose values include exact ints and also values that are not
    fn is_inexact_int(&self, ty: Type<'db>) -> bool {
        let db = self.db;
        match ty {
            Type::NominalInstance(instance) => instance.has_known_class(db, KnownClass::Int),
            Type::Restricted(restricted) => {
                restricted.modifier(db) == TypeModifier::Final
                    && self.is_inexact_int(restricted.type_argument(db))
            }
            Type::TypeVar(typevar) => {
                match typevar.typevar(db).bound_or_constraints(db, self.env) {
                    Some(TypeVarBoundOrConstraints::UpperBound(bound)) => {
                        self.is_inexact_int(bound)
                    }
                    Some(TypeVarBoundOrConstraints::Constraints(constraints)) => constraints
                        .elements(db)
                        .iter()
                        .any(|constraint| self.is_inexact_int(*constraint)),
                    None => false,
                }
            }
            _ => false,
        }
    }

    fn without_excluded(&self, ty: Type<'db>) -> Type<'db> {
        IntersectionBuilder::new(self.db, self.env)
            .add_positive(ty)
            .add_negative(self.excluded_type)
            .build()
    }
}
