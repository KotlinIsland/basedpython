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
