//! `basedpython_extensions.Overlapping` — a safe-variance escape hatch for input positions
//!
//! `Overlapping[Key]` is a parameter-only special form. it lets a covariant
//! (`out Key`) class declare a method that *consumes* `Key` without giving up
//! covariance, by pulling in two opposite directions:
//!
//! - at the call site it accepts an argument iff that argument is *not disjoint*
//!   from the specialized `Key`. so for a `Mapping[int, ...]`, `1 in m` and
//!   `object() in m` are accepted (both could-be an `int`), while `"a" in m` is
//!   rejected (`str` and `int` never overlap). this is looser than a plain `Key`
//!   parameter (which would reject `object()`) but stricter than `object` (which
//!   would accept `"a"`)
//! - inside the body the parameter is seen as `Key`'s upper bound, so the
//!   consumed value can never be funnelled back into `Key`-typed covariant
//!   storage. that erasure is the soundness guard
//!
//! `Overlapping` is the loose sibling of the (documented, not-yet-built)
//! `SafeVariance`: they share the two-faced structure and differ only in the
//! call-site relation (overlap vs. subtype)

use std::cell::RefCell;

use super::variance::{VarianceContext, VarianceInferable, VarianceTerm};
use super::visitor::any_over_type;
use super::{Type, UnionType, visitor};
use crate::types::generics::AliasPolicy;
use crate::types::{KnownClass, ProgramEnvironment};
use crate::{Db, FxIndexSet};

#[salsa::interned(debug, heap_size=ruff_memory_usage::heap_size)]
pub struct OverlappingType<'db> {
    #[returns(copy)]
    pub(crate) type_argument: Type<'db>,

    /// the type the body sees, once a specialization has replaced the type variable it was
    /// read from. `None` while that type is still the one `type_argument` gives
    #[returns(copy)]
    ceiling: Option<Type<'db>>,
}

pub(super) fn walk_overlapping_type<'db, V: visitor::TypeVisitor<'db> + ?Sized>(
    db: &'db dyn Db,
    overlapping_type: OverlappingType<'db>,
    visitor: &V,
) {
    visitor.visit_type(db, overlapping_type.type_argument(db));
    if let Some(ceiling) = overlapping_type.ceiling(db) {
        visitor.visit_type(db, ceiling);
    }
}

// The Salsa heap is tracked separately.
impl get_size2::GetSize for OverlappingType<'_> {}

impl<'db> OverlappingType<'db> {
    pub(crate) fn from_type_expression(db: &'db dyn Db, ty: Type<'db>) -> Type<'db> {
        Type::Overlapping(Self::new(db, ty, None))
    }

    /// rebuild this marker with its key and the type its body sees each passed through `map`
    pub(crate) fn map(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        mut map: impl FnMut(Type<'db>) -> Type<'db>,
    ) -> Type<'db> {
        let type_argument = map(self.type_argument(db));
        let ceiling = self.ceiling_to_keep(db, env).map(map);
        Type::Overlapping(Self::new(db, type_argument, ceiling))
    }

    /// like [`Self::map`], for a `map` that may fail
    pub(crate) fn try_map(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        mut map: impl FnMut(Type<'db>) -> Option<Type<'db>>,
    ) -> Option<Type<'db>> {
        let type_argument = map(self.type_argument(db))?;
        let ceiling = match self.ceiling_to_keep(db, env) {
            Some(ceiling) => Some(map(ceiling)?),
            None => None,
        };
        Some(Type::Overlapping(Self::new(db, type_argument, ceiling)))
    }

    /// the type the body sees, where a rebuilt marker has to keep it apart from its key. a key
    /// that mentions a type variable has it fixed here, before a specialization replaces the type
    /// variable: the `__contains__` of `tuple[int]` takes `Overlapping[int]`, and its body still
    /// sees `object`
    fn ceiling_to_keep(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Option<Type<'db>> {
        if let Some(ceiling) = self.ceiling(db) {
            return Some(ceiling);
        }
        let ceiling = self.value_type(db, env);
        (ceiling != self.type_argument(db)).then_some(ceiling)
    }

    /// The type a value of an `Overlapping[Key]` parameter is seen as *inside the
    /// method body*: the upper bound of the wrapped type argument. A covariant
    /// `Key` is thereby erased to its bound (`object` when unbounded), so it can
    /// never be written back into `Key`-typed storage.
    ///
    /// A bound may itself be a type parameter, which is a name rather than the ceiling this
    /// erasure needs, so `declared_ceiling` follows it to one.
    ///
    /// the type relation reads the marker as this type too: a method whose parameter is
    /// `Overlapping[Key]` can stand in for one whose parameter takes what the body sees, and for
    /// no narrower one
    pub(crate) fn value_type(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Type<'db> {
        if let Some(ceiling) = self.ceiling(db) {
            return ceiling;
        }
        let key = self.type_argument(db);
        if let Type::TypeVar(typevar) = key {
            return typevar.typevar(db).declared_ceiling(db, env);
        }
        // a type variable inside a key is erased the same way where the key is covariant in it,
        // since only there is the erased type one that every specialization of the key is
        // assignable to: the body of `ItemsView.__contains__(item: Overlapping[tuple[Key, Value]])`
        // sees `tuple[object, object]`. anywhere else the type variable is kept, so a key
        // `list[T]` is seen as `list[T]`, which `list[object]` would not stand for
        let typevars = RefCell::new(FxIndexSet::default());
        any_over_type(db, env, key, false, |ty| {
            if let Type::TypeVar(typevar) = ty {
                typevars.borrow_mut().insert(typevar);
            }
            false
        });
        typevars
            .into_inner()
            .into_iter()
            .filter(|typevar| {
                key.variance_of(db, env, typevar.identity(db))
                    .evaluate(db)
                    .is_covariant()
            })
            .fold(key, |ty, typevar| {
                let ceiling = typevar.typevar(db).declared_ceiling(db, env);
                ty.substitute_one_typevar(db, env, typevar, ceiling, AliasPolicy::Expand)
            })
    }

    /// whether a call admits an `argument` that is not assignable to `Key` but is assignable to
    /// the type the body sees: it does when `argument` is not disjoint from `Key`, so it could
    /// still be a `Key`. this checks what a call means, not whether one type can stand in for
    /// another, so the type relation leaves it out
    ///
    /// a `TypeInfo` equals the type it stands for, so where either side holds one, being disjoint
    /// does not rule out that the two are equal
    ///
    /// a `Never` key admits anything the body can take: it is not a real key domain but a
    /// materialization artifact, where every such argument must remain admissible
    pub(crate) fn admits_by_overlap(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        argument: Type<'db>,
    ) -> bool {
        let key = self.type_argument(db);
        key.is_never()
            || !key.is_disjoint_from(db, env, argument)
            || [key, argument].into_iter().any(|ty| {
                any_over_type(db, env, ty, false, |ty| {
                    ty.as_nominal_instance()
                        .is_some_and(|instance| instance.has_known_class(db, KnownClass::TypeInfo))
                })
            })
    }
}

impl<'db> Type<'db> {
    /// Erase each `Overlapping[Key]` marker a parameter type is made of to the
    /// type a body sees for it (`Key`'s upper bound). Used when binding a
    /// parameter's declared type inside the body, where the marker has no
    /// place — it exists only for the call binder.
    pub(crate) fn erase_overlapping(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Type<'db> {
        self.map_overlapping_members(db, env, |overlapping| overlapping.value_type(db, env))
    }

    /// `self` with each `Overlapping` marker it is made of, the whole type or a member of a
    /// union such as `Overlapping[Key] | None`, seen through a type alias, replaced by `map` of it
    pub(crate) fn map_overlapping_members(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        mut map: impl FnMut(OverlappingType<'db>) -> Type<'db>,
    ) -> Type<'db> {
        match self {
            Type::Overlapping(overlapping) => map(overlapping),
            Type::TypeAlias(alias) => {
                let value = alias.value_type(db);
                let mapped = value.map_overlapping_members(db, env, map);
                if mapped == value { self } else { mapped }
            }
            Type::Union(union)
                if union
                    .elements(db)
                    .iter()
                    .any(|element| matches!(element, Type::Overlapping(_))) =>
            {
                union.map(db, env, |element| match element {
                    Type::Overlapping(overlapping) => map(*overlapping),
                    other => *other,
                })
            }
            _ => self,
        }
    }

    /// the `Overlapping` markers a parameter type is made of, as [`Self::map_overlapping_members`]
    /// finds them, and the union of its other members, if it has any. `None` where there is no
    /// marker
    pub(crate) fn split_overlapping_members(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<(Vec<OverlappingType<'db>>, Option<Type<'db>>)> {
        match self {
            Type::Overlapping(overlapping) => Some((vec![overlapping], None)),
            Type::TypeAlias(alias) => alias.value_type(db).split_overlapping_members(db, env),
            Type::Union(union) => {
                let (markers, others): (Vec<_>, Vec<_>) = union
                    .elements(db)
                    .iter()
                    .partition(|element| matches!(element, Type::Overlapping(_)));
                let markers: Vec<_> = markers
                    .into_iter()
                    .filter_map(|element| match element {
                        Type::Overlapping(overlapping) => Some(overlapping),
                        _ => None,
                    })
                    .collect();
                (!markers.is_empty())
                    .then(|| (markers, Some(UnionType::from_elements(db, env, others))))
            }
            _ => None,
        }
    }
}

impl<'db> VarianceInferable<'db> for OverlappingType<'db> {
    // `Overlapping` is bivariant in its type argument: it constrains variance in
    // neither direction, matching the escape-hatch semantics (its whole purpose
    // is to let a covariant typevar appear in an input position without forcing
    // invariance).
    fn build_variance_term(self, _context: &VarianceContext<'_, 'db>) -> VarianceTerm<'db> {
        VarianceTerm::BIVARIANT
    }
}
