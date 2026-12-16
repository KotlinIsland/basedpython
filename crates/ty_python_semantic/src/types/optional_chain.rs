//! basedpython: what an optional chain (`a?.b`, `a?!`), a coalesce (`a ?? b`) and a force-unwrap
//! (`a!`) read off the value they are applied to
//!
//! a value each of whose arms besides `None` is a wrapped optional's present case (`int??`, which
//! is `Some[int | None] | None`) is read through the wrapper's `.value`, a present `None`
//! included, behind a type alias too. any other value is read as it is, without the arms the
//! operation takes as absent, so a `T` that holds a wrapper hands the wrapper on, as its type says

use crate::Db;
use crate::types::typevar::TypeVarBoundOrConstraints;
use crate::types::{IntersectionBuilder, KnownClass, ProgramEnvironment, Type, UnionType};

/// how an optional chain reaches the present value of its receiver
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptionalWrapperAccess {
    /// the present value is the receiver itself
    Never,
    /// every arm that is not `None` is a wrapped optional's present case: the present value is
    /// the receiver's `.value`
    Always,
}

/// the present value of an optional-chain receiver: what the next link reads off it where the
/// chain does not short-circuit
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OptionalChainPresent<'db> {
    /// the type of the present value
    pub(crate) ty: Type<'db>,
    /// how the chain reaches it
    pub(crate) wrapper: OptionalWrapperAccess,
    /// whether the receiver may be `None`, which the chain then short-circuits to
    pub(crate) short_circuits: bool,
}

/// `ty` where it is not `excluded`
fn without<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
    excluded: Type<'db>,
) -> Type<'db> {
    IntersectionBuilder::new(db, env)
        .add_positive(ty)
        .add_negative(excluded)
        .build()
}

/// the elements of `ty`'s union, behind any alias
fn arms<'db>(db: &'db dyn Db, ty: Type<'db>) -> Vec<Type<'db>> {
    match ty {
        Type::TypeAlias(alias) => arms(db, alias.value_type(db)),
        Type::Union(union) => union
            .elements(db)
            .iter()
            .flat_map(|element| arms(db, *element))
            .collect(),
        Type::Never => Vec::new(),
        _ => vec![ty],
    }
}

/// the present value of `receiver` in `receiver?.b`, which short-circuits to `None` where
/// `receiver` is `None`: what a wrapped optional holds, or `receiver` without `None`, which a
/// type variable that may be `None` (`T: A?`) is intersected with. `None` where the chain reads
/// `receiver` as it is
pub(crate) fn optional_chain_present<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    receiver: Type<'db>,
) -> Option<OptionalChainPresent<'db>> {
    let none = Type::none(db, env);
    let short_circuits = !receiver.is_dynamic() && !receiver.is_disjoint_from(db, env, none);
    if let Some(present) = receiver.wrapped_optional_value(db, env) {
        return Some(OptionalChainPresent {
            ty: present,
            wrapper: OptionalWrapperAccess::Always,
            short_circuits,
        });
    }
    if !short_circuits {
        return None;
    }
    let present = arms(db, receiver).into_iter().filter_map(|arm| {
        if arm.is_subtype_of(db, env, none) {
            None
        } else if arm.is_dynamic() || arm.is_disjoint_from(db, env, none) {
            Some(arm)
        } else {
            Some(without(db, env, arm, none))
        }
    });
    Some(OptionalChainPresent {
        ty: UnionType::from_elements(db, env, present),
        wrapper: OptionalWrapperAccess::Never,
        short_circuits,
    })
}

/// what `value!` force-unwraps `value` to: what a wrapped optional holds, or `value` without
/// `None` and exceptions, which it raises on. a type variable whose bound or constraints may be
/// one of those is intersected with what is left of it. `None` where `value` is never absent, so
/// there is nothing to unwrap
pub(crate) fn force_unwrapped<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    value: Type<'db>,
) -> Option<Type<'db>> {
    if let Some(present) = value.wrapped_optional_value(db, env) {
        return Some(present);
    }
    let none = Type::none(db, env);
    let base_exception = KnownClass::BaseException.to_instance(db, env);
    let is_exception =
        |ty: Type<'db>| !ty.is_dynamic() && ty.is_subtype_of(db, env, base_exception);
    let mut unwraps = false;
    let mut present = Vec::new();
    for arm in arms(db, value) {
        // an `Any` may be absent, so a force-unwrap of one unwraps what it holds
        if arm.is_dynamic() {
            unwraps = true;
            present.push(arm);
            continue;
        }
        if arm.is_subtype_of(db, env, none) || is_exception(arm) {
            unwraps = true;
            continue;
        }
        let may_be_exception = holds_exception_variable(db, env, arm, &is_exception)
            && !arm.is_disjoint_from(db, env, base_exception);
        let mut arm = arm;
        if !arm.is_disjoint_from(db, env, none) {
            unwraps = true;
            arm = without(db, env, arm, none);
        }
        if may_be_exception {
            unwraps = true;
            arm = without(db, env, arm, base_exception);
        }
        present.push(arm);
    }
    unwraps.then(|| UnionType::from_elements(db, env, present))
}

/// whether `ty` is a type variable, or an intersection with one (`T & not None`), whose bound or
/// constraints name an exception
fn holds_exception_variable<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
    is_exception: &impl Fn(Type<'db>) -> bool,
) -> bool {
    match ty {
        Type::TypeVar(typevar) => match typevar.typevar(db).bound_or_constraints(db, env) {
            Some(TypeVarBoundOrConstraints::UpperBound(bound)) => {
                arms(db, bound).into_iter().any(is_exception)
            }
            Some(TypeVarBoundOrConstraints::Constraints(constraints)) => {
                constraints.elements(db).iter().copied().any(is_exception)
            }
            None => false,
        },
        Type::Intersection(intersection) => intersection
            .positive(db)
            .iter()
            .any(|positive| holds_exception_variable(db, env, *positive, is_exception)),
        _ => false,
    }
}

/// the type of `left ?? right`: `left`'s present value, or `right` where `left` is `None`
pub(crate) fn coalesced<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    left: Type<'db>,
    right: Type<'db>,
) -> Type<'db> {
    let present = if left.is_subtype_of(db, env, Type::none(db, env)) {
        Type::Never
    } else {
        optional_chain_present(db, env, left).map_or(left, |present| present.ty)
    };
    if present.is_equivalent_to(db, env, right) {
        return present;
    }
    UnionType::from_two_elements(db, env, present, right)
}
