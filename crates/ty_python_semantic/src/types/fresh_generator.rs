//! basedpython: the items a fresh generator will yield
//!
//! a generator expression iterating something of known length yields a known
//! number of items, so a consumer can see them:
//!
//! ```py
//! a = tuple(str(x) for x in (1, 2, 3))  # (str, str, str)
//! ```
//!
//! a generator is stateful, and advancing it removes items, so the count is
//! only true of a generator nothing has had the chance to advance. it is
//! carried by the value a generator expression has just produced and dropped
//! wherever that value can be reached again:
//!
//! - a binding, `g = (... for ...)`, which also covers the result of `:=`, and an
//!   implicit instance attribute
//! - a parameter default, one object every call is handed
//! - a function's or lambda's inferred return type, and `typeof`
//! - the result of a call: a declared return type can't spell the items, so any
//!   it carries came in through an argument, which the callee may have advanced.
//!   an operator is a call too, and a folded `(g,) * 2` holds `g` twice
//!
//! where two types are simplified into one, the relation does read the items, so
//! a union never lets one generator's count speak for another value
//! ```py
//! g = (str(x) for x in (1, 2, 3))
//! next(g)
//! tuple(g)  # (*: str), two items at runtime
//! ```

use ruff_python_ast::{self as ast, helpers::any_over_expr};
use rustc_hash::FxHashSet;

use crate::Db;
use crate::types::instance::NominalInstanceType;
use crate::types::tuple::{TupleLength, TupleType};
use crate::types::visitor::any_over_type;
use crate::types::{ProgramEnvironment, Type, TypeContext, TypeMapping};

/// past this many items, spelling every one of them out costs more than knowing
/// the count is worth, so the generator is left as a plain one
const MAX_ITEMS: usize = 128;

impl<'db> Type<'db> {
    /// this type with the items of every fresh generator in it dropped, for a
    /// value that can be reached again after something may have advanced it
    #[must_use]
    pub(crate) fn forget_generator_items(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Type<'db> {
        if !any_over_type(db, env, self, false, |ty| {
            ty.as_nominal_instance()
                .is_some_and(NominalInstanceType::is_fresh_generator)
        }) {
            return self;
        }
        self.apply_type_mapping(
            db,
            env,
            &TypeMapping::ForgetGeneratorItems,
            TypeContext::default(),
        )
    }
}

/// whether a generator rebinds, with `:=`, a variable it reads once it has
/// started: in a later clause's iterable or a starred element. `:=` binds in the
/// scope around the generator, so the next pass of an outer clause reads the new
/// value, where inference read the one from before the generator
///
/// ```py
/// t = (1, 2, 3)
/// ((t := ()) for x in (1, 2) for y in t)  # 3 items, not 6
/// ```
pub(crate) fn rebinds_what_it_reads(generator: &ast::ExprGenerator) -> bool {
    let mut rebound = FxHashSet::default();
    let mut collect = |expr: &ast::Expr| {
        if let ast::Expr::Named(named) = expr
            && let ast::Expr::Name(name) = &*named.target
        {
            rebound.insert(name.id.clone());
        }
        false
    };
    // python forbids `:=` in a clause's iterable, so only the element and the
    // conditions can rebind
    any_over_expr(&generator.elt, &mut collect);
    for condition in generator
        .generators
        .iter()
        .flat_map(|comprehension| &comprehension.ifs)
    {
        any_over_expr(condition, &mut collect);
    }
    if rebound.is_empty() {
        return false;
    }
    let reads_rebound = |expr: &ast::Expr| {
        any_over_expr(
            expr,
            |expr| matches!(expr, ast::Expr::Name(name) if rebound.contains(&name.id)),
        )
    };
    generator
        .generators
        .iter()
        .skip(1)
        .any(|comprehension| reads_rebound(&comprehension.iter))
        || (generator.elt.is_starred_expr() && reads_rebound(&generator.elt))
}

/// how many items a generator expression yields, given how many each of its
/// clauses produces: every clause runs once for each item of the clauses before
/// it, and a starred element contributes each of its own items
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, get_size2::GetSize)]
pub(crate) struct ItemCount {
    /// at least this many
    minimum: usize,
    /// and no more
    exact: bool,
}

impl ItemCount {
    /// the count before any clause has run: the element, once
    pub(crate) const fn one() -> Self {
        Self {
            minimum: 1,
            exact: true,
        }
    }

    const fn is_zero(self) -> bool {
        self.exact && self.minimum == 0
    }

    /// the count once a clause producing `length` items runs for each item so far
    #[must_use]
    pub(crate) fn times(self, length: TupleLength) -> Option<Self> {
        let other = Self {
            minimum: length.minimum(),
            exact: length.maximum().is_some(),
        };
        if self.is_zero() || other.is_zero() {
            return Some(Self {
                minimum: 0,
                exact: true,
            });
        }
        Some(Self {
            minimum: self.minimum.checked_mul(other.minimum)?,
            exact: self.exact && other.exact,
        })
    }

    /// the count after a clause with an `if`, which may drop any item
    #[must_use]
    pub(crate) const fn filtered(self) -> Self {
        if self.is_zero() {
            self
        } else {
            Self {
                minimum: 0,
                exact: false,
            }
        }
    }

    /// this count, when it says something an unrefined generator doesn't
    pub(crate) fn known(self) -> Option<Self> {
        ((self.exact || self.minimum > 0) && self.minimum <= MAX_ITEMS).then_some(self)
    }

    /// the items of a generator yielding this many of `item`
    pub(crate) fn items<'db>(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        item: Type<'db>,
    ) -> TupleType<'db> {
        let prefix = std::iter::repeat_n(item, self.minimum);
        if self.exact {
            TupleType::heterogeneous(db, env, prefix)
        } else {
            TupleType::mixed(db, env, prefix, item, [])
        }
    }
}
