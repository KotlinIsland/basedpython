use crate::ProgramEnvironment;
use std::cell::{Cell, RefCell};

use itertools::{Either, Itertools};
use ruff_db::files::File;
use ruff_db::parsed::parsed_module;
use ruff_python_ast::name::Name;
use ruff_python_ast::{self as ast, NodeIndex, PySourceType};
use ruff_text_size::Ranged;
use rustc_hash::FxHashSet;
use smallvec::SmallVec;

use crate::{
    Db, FxIndexSet, FxOrderMap, TypeQualifiers,
    place::{
        DefinedPlace, Definedness, Place, PlaceAndQualifiers, Provenance, PublicTypePolicy,
        TypeOrigin,
    },
    types::{
        ApplySpecialization, ApplyTypeMappingVisitor, ClassLiteral, CycleDetector, DynamicType,
        GenericAlias, GenericContext, InstanceProjection, IntersectionType, KnownClass,
        KnownInstanceType, LintDiagnosticGuard, MaterializationKind, Parameter, Parameters,
        RecursiveType, Signature, Specialization, Type, TypeAliasType, TypeContext, TypeMapping,
        TypeVarVariance, UnionBuilder, UnionType, any_over_type,
        any_over_type_including_alias_arguments, binding_type,
        constraints::ConstraintSetBuilder,
        cyclic::TypeIdentity,
        definition_expression_type,
        generics::{
            AliasPolicy, enclosing_binding_contexts, specialization_variance,
            walk_specialization_types,
        },
        tuple::Tuple,
        type_alias::walk_type_alias_arguments,
        variance::VarianceInferable,
        visitor::{
            self, NonAtomicType, TypeCollector, TypeKind, TypeVisitor,
            any_over_type_with_opaque_self, find_over_type, walk_non_atomic_type,
            walk_type_with_recursion_guard,
        },
        walk_signature,
    },
};
use ty_python_core::{
    Program,
    definition::{Definition, DefinitionKind},
    scope::{FileScopeId, NodeWithScopeKind, ScopeId, ScopeKind},
    semantic_index,
};

/// Which end of a type variable's own declaration stands in for it when a bound that names it has
/// to be read without a specialization.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DeclaredEnd {
    /// The narrowest the variable can be — its declared lower bound, or `Never`.
    Floor,
    /// The widest the variable can be — its declared upper bound, or `object`.
    Ceiling,
}

impl<'db> Type<'db> {
    pub(crate) const fn is_type_var(self) -> bool {
        matches!(self, Type::TypeVar(_))
    }

    pub(crate) const fn as_typevar(self) -> Option<BoundTypeVarInstance<'db>> {
        match self {
            Type::TypeVar(bound_typevar) => Some(bound_typevar),
            _ => None,
        }
    }

    /// basedpython: whether this is the anonymous type parameter an unannotated parameter opens
    /// under `sound-types`, rather than a type anybody wrote.
    pub(crate) fn is_inferred_parameter_hole(self, db: &'db dyn Db) -> bool {
        matches!(
            self,
            Type::TypeVar(bound_typevar)
                if bound_typevar.typevar(db).kind(db) == TypeVarKind::InferredParameter
        )
    }

    /// This type with every type variable it names replaced by one end of that variable's own
    /// declaration.
    ///
    /// A bound may name another type parameter, and at the declaration nothing says what that
    /// parameter is. Reading each one at the end that makes the surrounding bound *widest* gives
    /// the most permissive type it can ever denote, so a check against it reports only what no
    /// specialization could rescue: an upper bound is widest at its ceiling, a lower bound at its
    /// floor. `def f[T, R: T..int]` is fine — `T` could be `bool` — while
    /// `class C[S = int, T: Sequence[S] = int]` has a default no `S` makes a `Sequence` of.
    ///
    /// `Self` is left alone: it is bound by the receiver, not by the list being declared.
    pub(crate) fn with_typevars_at_declared_end(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        end: DeclaredEnd,
    ) -> Type<'db> {
        /// A ceiling can name a type variable of its own, so the substitution repeats. Each round
        /// replaces a variable declared strictly earlier than the last, which the scope rule
        /// keeps acyclic — the cap is only there so a bound this rule never sanctioned cannot
        /// spin.
        const MAX_ROUNDS: usize = 8;

        let mut ty = self;
        for _ in 0..MAX_ROUNDS {
            let Some(bound_typevar) = find_over_type(db, env, ty, false, |ty| match ty {
                Type::TypeVar(bound_typevar) if !bound_typevar.typevar(db).is_self(db) => {
                    Some(bound_typevar)
                }
                _ => None,
            }) else {
                break;
            };
            let typevar = bound_typevar.typevar(db);
            let replacement = match end {
                DeclaredEnd::Ceiling => typevar.declared_ceiling(db, env),
                DeclaredEnd::Floor => typevar.lower_bound(db).unwrap_or(Type::Never),
            };
            ty = ty.apply_type_mapping(
                db,
                env,
                &TypeMapping::ApplySpecialization(ApplySpecialization::Single(
                    bound_typevar,
                    replacement,
                    AliasPolicy::Expand,
                )),
                TypeContext::default(),
            );
        }
        ty
    }

    /// A bound type variable tuple, or the runtime object for an unbound legacy declaration.
    pub(super) fn is_typevartuple_or_instance(self, db: &'db dyn Db) -> bool {
        match self {
            Self::TypeVar(typevar) => typevar.is_typevartuple(db),
            Self::KnownInstance(KnownInstanceType::TypeVar(typevar)) => {
                typevar.kind(db) == TypeVarKind::LegacyTypeVarTuple
            }
            _ => false,
        }
    }

    pub(crate) fn has_typevar(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> bool {
        any_over_type(db, env, self, false, |ty| matches!(ty, Type::TypeVar(_)))
    }

    /// basedpython: whether this parameter type spells out a generic class's type argument
    /// instead of naming it with a type variable.
    ///
    /// `items: list[T]` names it: `T` becomes whatever the argument's element type is, so
    /// solving `T` reports what the argument holds. `container: Wrapper[Callable[Concatenate[object, P], R]]`
    /// spells it out: the type argument has to be a callable of that shape, and the solved
    /// `P` and `R` describe the parameter's own demand rather than the argument.
    ///
    /// A fluid specialization may adopt the first — the call is telling the binding what it
    /// holds — but adopting the second would hand the argument the very type the parameter
    /// asked for, so an invariant container would accept a type argument that does not match
    /// it and nothing would report the mismatch.
    pub(crate) fn prescribes_type_arguments(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> bool {
        let Some((_, specialization)) = self.class_specialization(db, env) else {
            return false;
        };
        specialization
            .types(db)
            .iter()
            .any(|argument| !argument.is_type_var() && argument.has_typevar(db, env))
    }

    pub(crate) fn references_typevar(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        typevar_id: TypeVarIdentity<'db>,
    ) -> bool {
        any_over_type(db, env, self, false, |ty| match ty {
            Type::TypeVar(bound_typevar) => typevar_id == bound_typevar.typevar(db).identity(db),
            Type::KnownInstance(KnownInstanceType::TypeVar(typevar)) => {
                typevar_id == typevar.identity(db)
            }
            _ => false,
        })
    }

    /// Returns whether this type might reference `typevar_id`, including type-alias arguments.
    ///
    /// Other non-lazy type-variable visitors stop at type aliases because inspecting an alias's
    /// value can trigger lazy inference or expand a recursive definition. Receiver specialization
    /// still needs to notice `T` in `Alias[T]`, so this visitor inspects the already-available
    /// specialization arguments without evaluating the alias body.
    ///
    /// This deliberately over-approximates: `type Alias[T] = int` does not actually depend on
    /// `T`, and specialization can also erase an argument. That can cause an unnecessary
    /// receiver-specialization attempt, but actual receiver constraints are still solved before
    /// changing the signature. Applying the same traversal to visitors that use type-variable
    /// occurrences to drive inference or diagnostics can instead change behavior.
    ///
    /// TODO: Explore whether other type-variable visitors can safely inspect alias arguments,
    /// accounting for unused parameters and arguments erased by specialization.
    pub(crate) fn references_typevar_through_aliases(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        typevar_id: TypeVarIdentity<'db>,
    ) -> bool {
        any_over_type_including_alias_arguments(db, env, self, |ty| match ty {
            Type::TypeVar(typevar) => typevar_id == typevar.typevar(db).identity(db),
            Type::KnownInstance(KnownInstanceType::TypeVar(typevar)) => {
                typevar_id == typevar.identity(db)
            }
            _ => false,
        })
    }

    pub(crate) fn has_non_self_typevar(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> bool {
        any_over_type(
            db,
            env,
            self,
            false,
            |ty| matches!(ty, Type::TypeVar(tv) if !tv.typevar(db).is_self(db)),
        )
    }

    pub(crate) fn has_typevar_or_typevar_instance(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> bool {
        any_over_type(db, env, self, false, |ty| {
            matches!(
                ty,
                Type::KnownInstance(KnownInstanceType::TypeVar(_)) | Type::TypeVar(_)
            )
        })
    }

    /// Like [`Self::has_typevar_or_typevar_instance`], but ignores `Self`.
    ///
    /// `Self` is bound by the enclosing class rather than by the generic context currently being
    /// defined, so a type mentioning only `Self` leaves nothing unsolved in that context.
    pub(crate) fn has_non_self_typevar_or_typevar_instance(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> bool {
        any_over_type_with_opaque_self(db, env, self, |ty| match ty {
            Type::TypeVar(bound_typevar) => !bound_typevar.typevar(db).is_self(db),
            Type::KnownInstance(KnownInstanceType::TypeVar(_)) => true,
            _ => false,
        })
    }

    /// Whether this is a type variable that can only ever be solved to a `TypedDict`.
    ///
    /// Such a type variable is a stand-in for an as-yet-unknown `TypedDict`, so a construct that
    /// requires one (`**kwargs: Unpack[T]`) can accept it and defer until it is solved.
    pub(crate) fn is_typed_dict_bounded_typevar(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> bool {
        let Type::TypeVar(bound_typevar) = self else {
            return false;
        };
        match bound_typevar.typevar(db).bound_or_constraints(db, env) {
            Some(TypeVarBoundOrConstraints::UpperBound(bound)) => {
                bound.resolve_type_alias(db).is_typed_dict()
            }
            Some(TypeVarBoundOrConstraints::Constraints(constraints)) => constraints
                .elements(db)
                .iter()
                .all(|constraint| constraint.resolve_type_alias(db).is_typed_dict()),
            None => false,
        }
    }

    pub(crate) fn has_unspecialized_type_var(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> bool {
        // Contextual inference must not adopt an alias whose arguments still
        // contain placeholders from an enclosing generic call.
        any_over_type_including_alias_arguments(db, env, self, |ty| {
            matches!(
                ty,
                Type::Dynamic(DynamicType::UnspecializedTypeVar | DynamicType::PendingTypeVar)
            )
        })
    }

    pub(crate) fn has_provisional_marker(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> bool {
        any_over_type(db, env, self, false, Self::is_provisional_marker)
    }

    pub(super) const fn is_provisional_marker(self) -> bool {
        matches!(
            self,
            Self::Dynamic(
                DynamicType::UnspecializedTypeVar
                    | DynamicType::PendingTypeVar
                    | DynamicType::UnknownLambdaParameter
            )
        )
    }
}

/// A specific instance of a type variable that has not been bound to a generic context yet.
///
/// This is usually not the type that you want; if you are working with a typevar, in a generic
/// context, which might be specialized to a concrete type, you want [`BoundTypeVarInstance`]. This
/// type holds information that does not depend on which generic context the typevar is used in.
///
/// For a legacy typevar:
///
/// ```py
/// T = TypeVar("T")                       # [1]
/// def generic_function(t: T) -> T: ...   # [2]
/// ```
///
/// we will create a `TypeVarInstance` for the typevar `T` when it is instantiated. The type of `T`
/// at `[1]` will be a `KnownInstanceType::TypeVar` wrapping this `TypeVarInstance`. The typevar is
/// not yet bound to any generic context at this point.
///
/// The typevar is used in `generic_function`, which binds it to a new generic context. We will
/// create a [`BoundTypeVarInstance`] for this new binding of the typevar. The type of `T` at `[2]`
/// will be a `Type::TypeVar` wrapping this `BoundTypeVarInstance`.
///
/// For a PEP 695 typevar:
///
/// ```py
/// def generic_function[T](t: T) -> T: ...
/// #                          ╰─────╰─────────── [2]
/// #                    ╰─────────────────────── [1]
/// ```
///
/// the typevar is defined and immediately bound to a single generic context. Just like in the
/// legacy case, we will create a `TypeVarInstance` and [`BoundTypeVarInstance`], and the type of
/// `T` at `[1]` and `[2]` will be that `TypeVarInstance` and `BoundTypeVarInstance`, respectively.
#[salsa::interned(debug, heap_size=ruff_memory_usage::heap_size)]
pub struct TypeVarInstance<'db> {
    /// The identity of this typevar
    #[returns(copy)]
    pub(crate) identity: TypeVarIdentity<'db>,

    /// The upper bound or constraint on the type of this TypeVar, if any. Don't use this field
    /// directly; use the `bound_or_constraints` (or `upper_bound` and `constraints`) methods
    /// instead (to evaluate any lazy bound or constraints).
    #[returns(copy)]
    _bound_or_constraints: Option<TypeVarBoundOrConstraintsEvaluation<'db>>,

    /// basedpython: the lower bound of a bound range `T: Lower..Upper`, if any. A lower bound
    /// only ever accompanies an upper bound, since a range requires both ends. Don't use this
    /// field directly; use the `lower_bound` method instead (to evaluate any lazy bound).
    #[returns(copy)]
    _lower_bound: Option<TypeVarLowerBoundEvaluation<'db>>,

    /// The explicitly specified variance of the TypeVar
    #[returns(copy)]
    pub(super) explicit_variance: Option<TypeVarVariance>,

    /// The default type for this TypeVar, if any. Don't use this field directly, use the
    /// `default_type` method instead (to evaluate any lazy default).
    #[returns(copy)]
    _default: Option<TypeVarDefaultEvaluation<'db>>,
}

// The Salsa heap is tracked separately.
impl get_size2::GetSize for TypeVarInstance<'_> {}

pub(super) fn walk_type_var_type<'db, V: visitor::TypeVisitor<'db> + ?Sized>(
    db: &'db dyn Db,
    typevar: TypeVarInstance<'db>,
    visitor: &V,
) {
    if let Some(bound_or_constraints) = if visitor.should_visit_lazy_type_attributes() {
        typevar.bound_or_constraints(db, visitor.program_environment())
    } else {
        match typevar._bound_or_constraints(db) {
            Some(
                TypeVarBoundOrConstraintsEvaluation::Eager(bound_or_constraints)
                | TypeVarBoundOrConstraintsEvaluation::PackComponent(bound_or_constraints, _),
            ) => Some(bound_or_constraints),
            Some(
                TypeVarBoundOrConstraintsEvaluation::LazyUpperBound
                | TypeVarBoundOrConstraintsEvaluation::LazyConstraints,
            ) => {
                visitor.notify_skipped_lazy_type_attributes();
                None
            }
            _ => None,
        }
    } {
        walk_type_var_bounds(db, bound_or_constraints, visitor);
    }
    if let Some(lower_bound) = if visitor.should_visit_lazy_type_attributes() {
        typevar.lower_bound(db)
    } else {
        match typevar._lower_bound(db) {
            Some(TypeVarLowerBoundEvaluation::Eager(lower_bound)) => Some(lower_bound),
            _ => None,
        }
    } {
        visitor.visit_type(db, lower_bound);
    }
    if let Some(default_type) = if visitor.should_visit_lazy_type_attributes() {
        typevar.default_type(db, visitor.program_environment())
    } else {
        match typevar._default(db) {
            Some(TypeVarDefaultEvaluation::Eager(default_type)) => Some(default_type),
            Some(TypeVarDefaultEvaluation::Lazy) => {
                visitor.notify_skipped_lazy_type_attributes();
                None
            }
            _ => None,
        }
    } {
        visitor.visit_type(db, default_type);
    }
}

/// Evaluate and visit a type variable's bounds, constraints, and default.
///
/// The caller must guard against recursive types.
pub(super) fn walk_type_var_attributes<'db, V: visitor::TypeVisitor<'db> + ?Sized>(
    db: &'db dyn Db,
    typevar: TypeVarInstance<'db>,
    visitor: &V,
) {
    let env = visitor.program_environment();
    if let Some(bounds) = typevar.bound_or_constraints(db, env) {
        walk_type_var_bounds(db, bounds, visitor);
    }
    if let Some(default) = typevar.default_type(db, env) {
        visitor.visit_type(db, default);
    }
}

#[salsa::tracked]
impl<'db> TypeVarInstance<'db> {
    pub(crate) fn with_binding_context(
        self,
        db: &'db dyn Db,
        binding_context: Definition<'db>,
    ) -> BoundTypeVarInstance<'db> {
        BoundTypeVarInstance::new(
            db,
            self,
            BindingContext::Definition(binding_context),
            None,
            TypeVarNonce::NONE,
        )
    }

    fn with_name_suffix(self, db: &'db dyn Db, suffix: &str) -> Self {
        Self::new(
            db,
            self.identity(db).with_name_suffix(db, suffix),
            self._bound_or_constraints(db),
            self._lower_bound(db),
            self.explicit_variance(db),
            self._default(db),
        )
    }

    pub(super) fn with_identity(self, db: &'db dyn Db, identity: TypeVarIdentity<'db>) -> Self {
        Self::new(
            db,
            identity,
            self._bound_or_constraints(db),
            self._lower_bound(db),
            self.explicit_variance(db),
            self._default(db),
        )
    }

    pub(crate) fn name(self, db: &'db dyn Db) -> &'db Name {
        self.identity(db).name(db)
    }

    pub(crate) fn definition(self, db: &'db dyn Db) -> Option<Definition<'db>> {
        self.identity(db).definition(db)
    }

    /// basedpython: whether this is a type parameter a generic declares in its own brackets that
    /// no name reads: not in the generic's bases, its body, its methods or another parameter's
    /// bound. a name in a quoted annotation is parsed only as inference reads it, so it is not
    /// counted here
    fn is_unread_type_param(self, db: &'db dyn Db) -> bool {
        let Some(definition) = self.definition(db) else {
            return false;
        };
        if !matches!(
            definition.kind(db),
            DefinitionKind::TypeVar(_)
                | DefinitionKind::ParamSpec(_)
                | DefinitionKind::TypeVarTuple(_)
        ) {
            return false;
        }
        semantic_index(db, definition.program_file(db))
            .use_def_map(db, definition.file_scope(db))
            .definitions_with_usage()
            .any(|(_, binding, is_used)| binding == definition && !is_used)
    }

    pub fn kind(self, db: &'db dyn Db) -> TypeVarKind<'db> {
        self.identity(db).kind(db)
    }

    pub(crate) fn is_self(self, db: &'db dyn Db) -> bool {
        matches!(self.kind(db), TypeVarKind::TypingSelf { .. })
    }

    pub(crate) fn is_paramspec(self, db: &'db dyn Db) -> bool {
        self.kind(db).is_paramspec()
    }

    pub(crate) fn is_keyword_variadic(self, db: &'db dyn Db) -> bool {
        self.kind(db).is_keyword_variadic()
    }

    pub(crate) fn is_parameter_pack(self, db: &'db dyn Db) -> bool {
        self.kind(db).is_parameter_pack()
    }

    pub(crate) fn is_typevartuple(self, db: &'db dyn Db) -> bool {
        self.kind(db).is_typevartuple()
    }

    /// basedpython: whether this type variable carries a *pack* bound, which the generic solver
    /// must leave alone.
    ///
    /// A variadic pack's value is a tuple (`*Ts`) or a parameter list (`**Kwargs`), and its bound
    /// never describes that value: an unstarred bound describes each member and a starred one the
    /// pack's shape. Applying either as an ordinary upper bound would compare a tuple against an
    /// element type — and, in a contravariant position, intersect the two into the solution. The
    /// bound is checked where the pack is specialized instead.
    ///
    /// [`bound_or_constraints`](Self::bound_or_constraints) therefore hides it, and this is the
    /// only way to reach it.
    pub(crate) fn pack_bound(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<Type<'db>> {
        if !self.is_pack(db) {
            return None;
        }
        // a pack's bound never reaches the constraint set, so a bound naming another type
        // parameter has nowhere to record the relation it describes. it is reported where it is
        // written and dropped here, rather than silently checking nothing
        if self.bound_mentions_typevars(db) {
            return None;
        }
        match self._bound_or_constraints(db)? {
            TypeVarBoundOrConstraintsEvaluation::Eager(TypeVarBoundOrConstraints::UpperBound(
                bound,
            )) => Some(bound),
            TypeVarBoundOrConstraintsEvaluation::LazyUpperBound => self.lazy_bound(db, env),
            TypeVarBoundOrConstraintsEvaluation::Eager(TypeVarBoundOrConstraints::Constraints(
                _,
            ))
            | TypeVarBoundOrConstraintsEvaluation::LazyConstraints
            | TypeVarBoundOrConstraintsEvaluation::PackComponent(..) => None,
        }
    }

    pub(crate) fn has_pack_bound(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> bool {
        self.pack_bound(db, env).is_some()
    }

    /// Whether this type variable stands for a run of types (`*Ts`) or a field mapping
    /// (`**Kwargs`) rather than for a single type.
    fn is_pack(self, db: &'db dyn Db) -> bool {
        self.is_typevartuple(db) || self.is_keyword_variadic(db)
    }

    /// Whether either end of this type variable's bound names another type variable.
    ///
    /// Such a bound is a relation between two variables, and the constraint set is what expresses
    /// one — so the paths that treat a declared bound as a concrete type have to leave it alone
    /// and let [`SpecializationBuilder`](crate::types::generics::SpecializationBuilder) conjoin
    /// it instead. `Self` does not count: it is bound by the receiver, not by the generic context
    /// being solved.
    #[salsa::tracked(returns(copy), cycle_result=|_, _, _| false, heap_size=ruff_memory_usage::heap_size)]
    pub(crate) fn bound_mentions_typevars(self, db: &'db dyn Db) -> bool {
        // an eagerly-unbounded type variable is the common case and must not force anything
        if self._bound_or_constraints(db).is_none() && self._lower_bound(db).is_none() {
            return false;
        }
        let Some(definition) = self.definition(db) else {
            return false;
        };
        let env = ProgramEnvironment::from_definition(definition);
        let mentions = |ty: Type<'db>| ty.has_non_self_typevar_or_typevar_instance(db, &env);
        // read the bound directly rather than through `bound_or_constraints`, which hides a
        // variadic pack's — a pack bound is one of the callers that needs this answer
        let upper = match self._bound_or_constraints(db) {
            Some(TypeVarBoundOrConstraintsEvaluation::Eager(
                TypeVarBoundOrConstraints::UpperBound(bound),
            )) => Some(bound),
            Some(TypeVarBoundOrConstraintsEvaluation::LazyUpperBound) => self.lazy_bound(db, &env),
            // constraints naming a type variable are rejected outright, so there is never one
            // here to hide from the paths below
            _ => None,
        };
        upper.is_some_and(mentions) || self.lower_bound(db).is_some_and(mentions)
    }

    /// Whether this type variable is declared with a default, without inferring what it is.
    pub(crate) fn has_default(self, db: &'db dyn Db) -> bool {
        self._default(db).is_some()
    }

    pub(crate) fn upper_bound(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<Type<'db>> {
        if let Some(TypeVarBoundOrConstraints::UpperBound(ty)) = self.bound_or_constraints(db, env)
        {
            Some(ty)
        } else {
            None
        }
    }

    /// A simple type variable has no bound, constraints, or default.
    pub(super) fn is_simple(self, db: &'db dyn Db) -> bool {
        match self.kind(db) {
            TypeVarKind::LegacyTypeVar | TypeVarKind::Pep695TypeVar => {
                self._bound_or_constraints(db).is_none() && self._default(db).is_none()
            }
            _ => false,
        }
    }

    /// basedpython: whether this type variable's bound is a range with a lower end, without
    /// evaluating a lazy bound. [`Self::is_simple`] does not look at it
    pub(super) fn has_lower_bound(self, db: &'db dyn Db) -> bool {
        self._lower_bound(db).is_some()
    }

    /// Returns whether this type variable has constraints without evaluating a lazy bound.
    pub(super) fn is_constrained(self, db: &'db dyn Db) -> bool {
        matches!(
            self._bound_or_constraints(db),
            Some(
                TypeVarBoundOrConstraintsEvaluation::Eager(TypeVarBoundOrConstraints::Constraints(
                    _
                )) | TypeVarBoundOrConstraintsEvaluation::LazyConstraints
            )
        )
    }

    pub(crate) fn constraints(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<&'db [Type<'db>]> {
        if let Some(TypeVarBoundOrConstraints::Constraints(tuple)) =
            self.bound_or_constraints(db, env)
        {
            Some(tuple.elements(db))
        } else {
            None
        }
    }

    /// The declared ceiling on this type variable, as a type rather than as a name.
    ///
    /// A bound may be another type parameter (`def f[T, R: T]`), and a name is no ceiling at all
    /// to a caller that wants to measure a value against one — so the chain is followed until it
    /// reaches something that is not a type variable. An unbounded parameter is capped by
    /// `object`, and a constrained one by the union of its constraints.
    ///
    /// The scope rule makes the chain acyclic: a bound may only name a parameter declared before
    /// it, and one that breaks that rule is dropped rather than installed.
    pub(crate) fn declared_ceiling(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Type<'db> {
        let mut typevar = self;
        loop {
            let ceiling = match typevar.bound_or_constraints(db, env) {
                Some(bound_or_constraints) => bound_or_constraints.as_type(db, env),
                None => return Type::object(),
            };
            match ceiling {
                Type::TypeVar(named) => typevar = named.typevar(db),
                ceiling => return ceiling,
            }
        }
    }

    pub(crate) fn bound_or_constraints(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<TypeVarBoundOrConstraints<'db>> {
        if let Some(TypeVarBoundOrConstraintsEvaluation::PackComponent(bound_or_constraints, _)) =
            self._bound_or_constraints(db)
        {
            return Some(bound_or_constraints);
        }
        // basedpython: a variadic pack's bound is never an upper bound on the pack's own value,
        // so it is kept out of the type lattice entirely — reach it through
        // [`pack_bound`](Self::pack_bound) instead
        if self.is_pack(db) {
            return None;
        }
        self._bound_or_constraints(db).and_then(|w| match w {
            TypeVarBoundOrConstraintsEvaluation::Eager(bound_or_constraints)
            | TypeVarBoundOrConstraintsEvaluation::PackComponent(bound_or_constraints, _) => {
                Some(bound_or_constraints)
            }
            TypeVarBoundOrConstraintsEvaluation::LazyUpperBound => self
                .lazy_bound(db, env)
                .map(TypeVarBoundOrConstraints::UpperBound),
            TypeVarBoundOrConstraintsEvaluation::LazyConstraints => self
                .lazy_constraints(db, env)
                .map(TypeVarBoundOrConstraints::Constraints),
        })
    }

    /// basedpython: returns the lower bound of this typevar, if it was declared with a bound
    /// range `T: Lower..Upper`.
    pub(crate) fn lower_bound(self, db: &'db dyn Db) -> Option<Type<'db>> {
        match self._lower_bound(db)? {
            TypeVarLowerBoundEvaluation::Eager(ty) => Some(ty),
            TypeVarLowerBoundEvaluation::Lazy => self.lazy_lower_bound(db),
        }
    }

    #[salsa::tracked(
        returns(copy),
        cycle_fn=lazy_lower_bound_cycle_recover,
        cycle_initial=|_, _, _, _| None,
        heap_size=ruff_memory_usage::heap_size
    )]
    fn lazy_lower_bound(self, db: &'db dyn Db) -> Option<Type<'db>> {
        let definition = self.definition(db)?;
        let module = parsed_module(db, definition.program_file(db).python_file(db)).load(db);
        let DefinitionKind::TypeVar(typevar) = definition.kind(db) else {
            return None;
        };
        let lower =
            definition_expression_type(db, definition, typevar.node(&module).lower_bound.as_ref()?);

        // the lower end follows the same scope rule as the upper one, and is dropped for the
        // same reason when it breaks it
        if bound_scope_violation(db, self, lower).is_some() {
            return None;
        }

        Some(lower)
    }

    pub(crate) fn default_type(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<Type<'db>> {
        let visitor = TypeVarDefaultVisitor::new(None);
        self.default_type_impl(db, env, &visitor)
    }

    fn default_type_impl(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        visitor: &TypeVarDefaultVisitor<'db>,
    ) -> Option<Type<'db>> {
        visitor.visit(db, self, || {
            self._default(db).and_then(|default| match default {
                TypeVarDefaultEvaluation::Eager(ty) => Some(ty),
                TypeVarDefaultEvaluation::Lazy => self.lazy_default_impl(db, env, visitor),
            })
        })
    }

    fn materialize_impl(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        materialization_kind: MaterializationKind,
        visitor: &ApplyTypeMappingVisitor<'_, 'db>,
    ) -> Self {
        Self::new(
            db,
            self.identity(db),
            self._bound_or_constraints(db)
                .and_then(|bound_or_constraints| match bound_or_constraints {
                    TypeVarBoundOrConstraintsEvaluation::Eager(bound_or_constraints) => Some(
                        bound_or_constraints
                            .materialize_impl(db, env, materialization_kind, visitor)
                            .into(),
                    ),
                    TypeVarBoundOrConstraintsEvaluation::PackComponent(
                        bound_or_constraints,
                        declared,
                    ) => Some(TypeVarBoundOrConstraintsEvaluation::PackComponent(
                        bound_or_constraints.materialize_impl(
                            db,
                            env,
                            materialization_kind,
                            visitor,
                        ),
                        declared,
                    )),
                    TypeVarBoundOrConstraintsEvaluation::LazyUpperBound => {
                        self.lazy_bound(db, visitor.env).map(|bound| {
                            TypeVarBoundOrConstraints::UpperBound(bound)
                                .materialize_impl(db, env, materialization_kind, visitor)
                                .into()
                        })
                    }
                    TypeVarBoundOrConstraintsEvaluation::LazyConstraints => {
                        self.lazy_constraints(db, visitor.env).map(|constraints| {
                            TypeVarBoundOrConstraints::Constraints(constraints)
                                .materialize_impl(db, env, materialization_kind, visitor)
                                .into()
                        })
                    }
                }),
            self._lower_bound(db)
                .and_then(|lower_bound| match lower_bound {
                    TypeVarLowerBoundEvaluation::Eager(ty) => Some(
                        ty.materialize(db, env, materialization_kind, visitor)
                            .into(),
                    ),
                    TypeVarLowerBoundEvaluation::Lazy => self.lazy_lower_bound(db).map(|ty| {
                        ty.materialize(db, env, materialization_kind, visitor)
                            .into()
                    }),
                }),
            self.explicit_variance(db),
            self._default(db).and_then(|default| match default {
                TypeVarDefaultEvaluation::Eager(ty) => Some(
                    ty.materialize(db, env, materialization_kind, visitor)
                        .into(),
                ),
                TypeVarDefaultEvaluation::Lazy => self.lazy_default(db, visitor.env).map(|ty| {
                    ty.materialize(db, env, materialization_kind, visitor)
                        .into()
                }),
            }),
        )
    }

    fn to_instance(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<InstanceProjection<Self>> {
        let bound_or_constraints = match self.bound_or_constraints(db, env)? {
            TypeVarBoundOrConstraints::UpperBound(upper_bound) => upper_bound
                .to_instance(db, env)?
                .map(TypeVarBoundOrConstraints::UpperBound),
            TypeVarBoundOrConstraints::Constraints(constraints) => constraints
                .to_instance(db, env)?
                .map(TypeVarBoundOrConstraints::Constraints),
        };
        let lower_bound = match self.lower_bound(db) {
            Some(lower_bound) => Some(lower_bound.to_instance(db, env)?),
            None => None,
        };
        let identity = TypeVarIdentity::new(
            db,
            Name::concat(&[self.name(db).as_str(), "'instance"]),
            None, // definition
            self.kind(db),
        );
        // the projection is only exact if both ends of the bound project exactly
        let is_exact = bound_or_constraints.is_exact()
            && lower_bound
                .as_ref()
                .is_none_or(InstanceProjection::is_exact);
        Some(InstanceProjection::new(
            Self::new(
                db,
                identity,
                Some(bound_or_constraints.into_inner().into()),
                lower_bound.map(|lower_bound| lower_bound.into_inner().into()),
                self.explicit_variance(db),
                None, // _default
            ),
            is_exact,
        ))
    }

    fn type_is_self_referential(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        ty: Type<'db>,
        visitor: &TypeVarDefaultVisitor<'db>,
    ) -> bool {
        type SeenTypes<'db> = SmallVec<[TypeIdentity<'db>; 1]>;

        #[derive(Copy, Clone)]
        struct State<'db, 'a> {
            db: &'db dyn Db,
            env: &'a ProgramEnvironment<'db>,
            visitor: &'a TypeVarDefaultVisitor<'db>,
            seen_typevars: &'a RefCell<FxHashSet<TypeVarInstance<'db>>>,
            seen_types: &'a RefCell<SeenTypes<'db>>,
        }

        fn typevar_default_is_self_referential<'db>(
            state: State<'db, '_>,
            env: &ProgramEnvironment<'db>,
            typevar: TypeVarInstance<'db>,
            self_identity: TypeVarIdentity<'db>,
        ) -> bool {
            let db = state.db;

            if typevar.identity(db) == self_identity {
                return true;
            }

            if !state.seen_typevars.borrow_mut().insert(typevar) {
                return false;
            }

            typevar
                .default_type_impl(db, state.env, state.visitor)
                .is_some_and(|default_ty| {
                    type_is_self_referential_impl(state, env, default_ty, self_identity)
                })
        }

        fn type_alias_is_self_referential<'db>(
            state: State<'db, '_>,
            env: &ProgramEnvironment<'db>,
            type_alias: TypeAliasType<'db>,
            self_identity: TypeVarIdentity<'db>,
        ) -> bool {
            let db = state.db;
            let specialization = type_alias.specialization(db);
            // A nested specialization can contain self even when its alias body was already visited.
            if let Some(specialization) = specialization {
                if specialization
                    .types(db)
                    .iter()
                    .any(|ty| type_is_self_referential_impl(state, env, *ty, self_identity))
                {
                    return true;
                }
            } else if let Some(generic_context) = type_alias.generic_context(db)
                && generic_context.variables(db).any(|typevar| {
                    typevar_default_is_self_referential(
                        state,
                        env,
                        typevar.typevar(db),
                        self_identity,
                    )
                })
            {
                return true;
            }

            {
                let mut seen_types = state.seen_types.borrow_mut();
                // The shared recursive identity also stops specializations that keep growing.
                let identity = Type::TypeAlias(type_alias).to_type_identity(db);
                if seen_types.contains(&identity) {
                    return false;
                }
                seen_types.push(identity);
            }

            let value_type = if specialization.is_some() {
                type_alias.value_type(db)
            } else {
                type_alias.raw_value_type(db)
            };
            type_is_self_referential_impl(state, env, value_type, self_identity)
        }

        fn type_is_self_referential_impl<'db>(
            state: State<'db, '_>,
            env: &ProgramEnvironment<'db>,
            ty: Type<'db>,
            self_identity: TypeVarIdentity<'db>,
        ) -> bool {
            // `Self` is opaque here: its upper bound names the enclosing class's own type
            // parameters, so descending into it would make `class C[T = Self]` look like a
            // typevar whose default refers back to itself.
            any_over_type_with_opaque_self(state.db, env, ty, |inner_ty| match inner_ty {
                Type::TypeVar(bound_typevar) => typevar_default_is_self_referential(
                    state,
                    env,
                    bound_typevar.typevar(state.db),
                    self_identity,
                ),
                Type::KnownInstance(KnownInstanceType::TypeVar(typevar)) => {
                    typevar_default_is_self_referential(state, env, typevar, self_identity)
                }
                Type::TypeAlias(alias) => {
                    type_alias_is_self_referential(state, env, alias, self_identity)
                }
                Type::Recursive(recursive) => {
                    let db = state.db;
                    if recursive.arguments(db).is_some_and(|arguments| {
                        arguments
                            .types(db)
                            .iter()
                            .any(|ty| type_is_self_referential_impl(state, env, *ty, self_identity))
                    }) {
                        return true;
                    }
                    {
                        let mut seen_types = state.seen_types.borrow_mut();
                        let identity = Type::Recursive(recursive).to_type_identity(db);
                        if seen_types.contains(&identity) {
                            return false;
                        }
                        seen_types.push(identity);
                    }
                    type_is_self_referential_impl(
                        state,
                        env,
                        recursive.unfold(db, state.env).into_type(),
                        self_identity,
                    )
                }
                Type::KnownInstance(KnownInstanceType::TypeAliasType(alias)) => {
                    type_alias_is_self_referential(state, env, alias, self_identity)
                }
                _ => false,
            })
        }

        let seen_typevars = RefCell::new(FxHashSet::default());
        let seen_types = RefCell::new(SeenTypes::new());

        let state = State {
            db,
            env,
            visitor,
            seen_typevars: &seen_typevars,
            seen_types: &seen_types,
        };

        type_is_self_referential_impl(state, env, ty, self.identity(db))
    }

    /// Returns the "unchecked" upper bound of a type variable instance.
    /// `lazy_bound` checks if the upper bound type is generic (generic upper bound is not allowed).
    #[salsa::tracked(
        returns(copy),
        cycle_fn=lazy_bound_cycle_recover,
        cycle_initial=|_, _, _, _| None,
        heap_size=ruff_memory_usage::heap_size
    )]
    fn lazy_bound_unchecked(self, db: &'db dyn Db) -> Option<Type<'db>> {
        let definition = self.definition(db)?;
        let program_file = definition.program_file(db);
        let python_file = program_file.python_file(db);
        let module = parsed_module(db, python_file).load(db);
        let ty = match definition.kind(db) {
            // PEP 695 typevar
            DefinitionKind::TypeVar(typevar) => {
                let typevar_node = typevar.node(&module);
                definition_expression_type(db, definition, typevar_node.bound.as_ref()?)
            }
            // basedpython: `*Ts: int` bounds every element of the pack
            DefinitionKind::TypeVarTuple(typevartuple) => {
                let typevartuple_node = typevartuple.node(&module);
                definition_expression_type(db, definition, typevartuple_node.bound.as_ref()?)
            }
            // basedpython: `**Kwargs: int` bounds every field of a keyword-variadic pack
            DefinitionKind::ParamSpec(paramspec) => {
                let paramspec_node = paramspec.node(&module);
                definition_expression_type(db, definition, paramspec_node.bound.as_ref()?)
            }
            // legacy typevar
            DefinitionKind::Assignment(assignment) => {
                let call_expr = assignment.value(&module).as_call_expr()?;
                let expr = &call_expr.arguments.find_keyword("bound")?.value;
                definition_expression_type(db, definition, expr)
            }
            // basedpython: an unannotated parameter's hole is bounded by everything the
            // function requires of it, which is read out of the body it is used in
            DefinitionKind::Parameter(_) => {
                crate::types::inferred_signature::inferred_parameter_bound(db, definition)
            }
            _ => return None,
        };

        Some(ty)
    }

    /// basedpython: whether this pack's bound was written starred — `*Ts: *(int, str)` or
    /// `**Kwargs: **{"a": int}` — which bounds the pack *as a whole* rather than element by
    /// element.
    ///
    /// The star count follows the pack's declaration, so the shape of the bound expression is
    /// what distinguishes the two readings: an unstarred `*Ts: int` bounds each element, and the
    /// starred `*Ts: *tuple[int, ...]` bounds the pack itself.
    #[salsa::tracked(returns(copy), heap_size=ruff_memory_usage::heap_size)]
    pub(crate) fn has_whole_pack_bound(self, db: &'db dyn Db) -> bool {
        let Some(definition) = self.definition(db) else {
            return false;
        };
        let module = parsed_module(db, definition.program_file(db).python_file(db)).load(db);
        let bound = match definition.kind(db) {
            DefinitionKind::TypeVarTuple(typevartuple) => &typevartuple.node(&module).bound,
            DefinitionKind::ParamSpec(paramspec) => &paramspec.node(&module).bound,
            _ => return false,
        };
        bound
            .as_deref()
            .is_some_and(|bound| matches!(bound, ast::Expr::Starred(_)))
    }

    /// basedpython: whether this parameter is an anonymous hole rather than an entry someone
    /// wrote in a `[...]` list — the one a `some T` annotation declares, or the one an
    /// unannotated parameter opens under `sound-types`.
    ///
    /// A hole is not a supplyable position — it takes the name of the parameter that opened
    /// it — so anything that offers or reads back a type parameter list has to leave it out.
    #[salsa::tracked(returns(copy), heap_size=ruff_memory_usage::heap_size)]
    pub(crate) fn is_some_hole(self, db: &'db dyn Db) -> bool {
        if self.kind(db) == TypeVarKind::InferredParameter {
            return true;
        }
        let Some(definition) = self.definition(db) else {
            return false;
        };
        let module = parsed_module(db, definition.program_file(db).python_file(db)).load(db);
        match definition.kind(db) {
            DefinitionKind::TypeVar(typevar) => typevar.node(&module).is_some_hole,
            _ => false,
        }
    }

    /// basedpython: whether this is a type parameter someone wrote in a `[...]` list, which a type
    /// argument can be given to. `Self` is bound by the receiver, and a hole by its parameter.
    pub(crate) fn takes_type_argument(self, db: &'db dyn Db) -> bool {
        !self.is_self(db) && !self.is_some_hole(db)
    }

    fn lazy_bound(self, db: &'db dyn Db, _env: &ProgramEnvironment<'db>) -> Option<Type<'db>> {
        let bound = self.lazy_bound_unchecked(db)?;

        // a bound naming a type parameter that is already in scope is kept — `def f[T, R: T]`.
        // one naming a parameter that is not is reported *and dropped*, because the consumers
        // that reduce a type variable to its bound recurse into it
        if bound_scope_violation(db, self, bound).is_some() {
            return None;
        }

        Some(bound)
    }

    /// Returns the "unchecked" constraints of a type variable instance.
    /// `lazy_constraints` checks if any of the constraint types are generic (generic constraints are not allowed).
    #[salsa::tracked(
        returns(copy),
        cycle_fn=lazy_constraints_cycle_recover,
        cycle_initial=|_, _, _, _| None,
        heap_size=ruff_memory_usage::heap_size
    )]
    fn lazy_constraints_unchecked(self, db: &'db dyn Db) -> Option<TypeVarConstraints<'db>> {
        let definition = self.definition(db)?;
        let program_file = definition.program_file(db);
        let python_file = program_file.python_file(db);
        let env = ProgramEnvironment::from_file(program_file);
        let module = parsed_module(db, python_file).load(db);
        let constraints = match definition.kind(db) {
            // PEP 695 typevar
            DefinitionKind::TypeVar(typevar) => {
                let typevar_node = typevar.node(&module);
                let bound =
                    definition_expression_type(db, definition, typevar_node.bound.as_ref()?);
                if let Some(tuple) = bound.tuple_instance_spec(db, &env)
                    && let Tuple::Fixed(tuple) = tuple.into_owned()
                {
                    TypeVarConstraints::new(db, tuple.owned_elements())
                } else {
                    TypeVarConstraints::new(db, [Type::unknown()].as_slice())
                }
            }
            // legacy typevar
            DefinitionKind::Assignment(assignment) => {
                let call_expr = assignment.value(&module).as_call_expr()?;
                TypeVarConstraints::new(
                    db,
                    call_expr
                        .arguments
                        .args
                        .iter()
                        .skip(1)
                        .map(|arg| definition_expression_type(db, definition, arg))
                        .collect::<Box<_>>(),
                )
            }
            _ => return None,
        };

        Some(constraints)
    }

    fn lazy_constraints(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<TypeVarConstraints<'db>> {
        let constraints = self.lazy_constraints_unchecked(db)?;

        if constraints
            .elements(db)
            .iter()
            .any(|ty| ty.has_typevar_or_typevar_instance(db, env))
        {
            return None;
        }

        Some(constraints)
    }

    /// Returns the "unchecked" default type of a type variable instance.
    /// `lazy_default` checks if the default type is not self-referential.
    #[salsa::tracked(returns(copy), cycle_initial=|_, id, _, _| Some(Type::divergent(id)), cycle_fn=lazy_default_cycle_recover, heap_size=ruff_memory_usage::heap_size)]
    fn lazy_default_unchecked(self, db: &'db dyn Db) -> Option<Type<'db>> {
        fn convert_type_to_paramspec_value<'db>(db: &'db dyn Db, ty: Type<'db>) -> Type<'db> {
            let parameters = match ty {
                Type::NominalInstance(nominal_instance)
                    if nominal_instance.has_known_class(db, KnownClass::EllipsisType) =>
                {
                    Parameters::gradual_form()
                }
                Type::NominalInstance(nominal_instance) => nominal_instance
                    .own_tuple_spec(db)
                    .map_or_else(Parameters::unknown, |tuple_spec| {
                        match tuple_spec.as_ref() {
                            Tuple::Fixed(tuple) => {
                                Parameters::standard(tuple.iter_all_elements().map(|ty| {
                                    Parameter::positional_only(None).with_annotated_type(ty)
                                }))
                            }
                            // A `ParamSpec` default cannot contain a variable-length tuple, so this
                            // branch only recovers from an invalid type expression.
                            Tuple::Variable(_) => Parameters::unknown(),
                        }
                    }),
                Type::Dynamic(dynamic) => match dynamic {
                    DynamicType::Todo(_) => Parameters::todo(),
                    DynamicType::Any
                    | DynamicType::Unknown
                    | DynamicType::UnknownGeneric(_)
                    | DynamicType::UnspecializedTypeVar
                    | DynamicType::PendingTypeVar
                    | DynamicType::UnknownLambdaParameter
                    | DynamicType::OpenElement
                    | DynamicType::InvalidConcatenateUnknown
                    | DynamicType::AmbiguousOverload
                    | DynamicType::Widened(_) => Parameters::unknown(),
                },
                Type::Divergent(_) => Parameters::unknown(),
                Type::TypeVar(typevar) if typevar.is_parameter_pack(db) => {
                    return ty;
                }
                Type::KnownInstance(KnownInstanceType::TypeVar(typevar))
                    if typevar.is_parameter_pack(db) =>
                {
                    return ty;
                }
                _ => Parameters::unknown(),
            };
            Type::paramspec_value_callable(db, parameters)
        }

        let definition = self.definition(db)?;
        let program_file = definition.program_file(db);
        let python_file = program_file.python_file(db);
        let module = parsed_module(db, python_file).load(db);
        let ty = match definition.kind(db) {
            // PEP 695 typevar
            DefinitionKind::TypeVar(typevar) => {
                let typevar_node = typevar.node(&module);
                let default_ty =
                    definition_expression_type(db, definition, typevar_node.default.as_ref()?);
                // basedpython: one bounded by the top parameters form, `P: (*: *, **: *)`, is
                // a `ParamSpec`, whose default is a parameter list
                if self.is_paramspec(db) && default_ty.as_paramspec_value(db).is_none() {
                    convert_type_to_paramspec_value(db, default_ty)
                } else {
                    default_ty
                }
            }
            // legacy typevar / ParamSpec
            DefinitionKind::Assignment(assignment) => {
                let call_expr = assignment.value(&module).as_call_expr()?;
                let func_ty = definition_expression_type(db, definition, &call_expr.func);
                let known_class = func_ty.as_class_literal().and_then(|cls| cls.known(db));
                let expr = &call_expr.arguments.find_keyword("default")?.value;
                let default_type = definition_expression_type(db, definition, expr);
                if matches!(
                    known_class,
                    Some(KnownClass::ParamSpec | KnownClass::ExtensionsParamSpec)
                ) {
                    convert_type_to_paramspec_value(db, default_type)
                } else {
                    default_type
                }
            }
            // PEP 695 ParamSpec
            DefinitionKind::ParamSpec(paramspec) => {
                let paramspec_node = paramspec.node(&module);
                let default_ty =
                    definition_expression_type(db, definition, paramspec_node.default.as_ref()?);
                convert_type_to_paramspec_value(db, default_ty)
            }
            // PEP 695 TypeVarTuple
            DefinitionKind::TypeVarTuple(typevartuple) => {
                let typevartuple_node = typevartuple.node(&module);
                definition_expression_type(db, definition, typevartuple_node.default.as_ref()?)
            }
            // basedpython: an unannotated parameter's hole defaults to the parameter's own
            // default value, so a call that omits the argument still names its type
            DefinitionKind::Parameter(_) => {
                crate::types::inferred_signature::inferred_parameter_default(db, definition)?
            }
            _ => return None,
        };

        Some(ty)
    }

    fn lazy_default(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Option<Type<'db>> {
        let visitor = TypeVarDefaultVisitor::new(None);
        self.lazy_default_impl(db, env, &visitor)
    }

    fn lazy_default_impl(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        visitor: &TypeVarDefaultVisitor<'db>,
    ) -> Option<Type<'db>> {
        let default = self.lazy_default_unchecked(db)?;

        // Unlike bounds/constraints, default types are allowed to be generic
        // (https://typing.python.org/en/latest/spec/generics.html#defaults-for-type-parameters).
        // Here we simply check for non-self-referential.
        // TODO: We should also check for non-forward references.
        if self.type_is_self_referential(db, env, default, visitor) {
            return None;
        }

        Some(default)
    }

    pub fn bind_pep695(self, db: &'db dyn Db) -> Option<BoundTypeVarInstance<'db>> {
        if !matches!(
            self.identity(db).kind(db),
            TypeVarKind::Pep695TypeVar | TypeVarKind::Pep695ParamSpec
        ) {
            return None;
        }
        let typevar_definition = self.definition(db)?;
        let index = semantic_index(db, typevar_definition.program_file(db));
        let (_, child) = index
            .child_scopes(typevar_definition.file_scope(db))
            .next()?;
        GenericContext::of_node(db, child.node(), index)?.binds_typevar(db, self)
    }
}

/// How a type variable's bound names a type variable it may not name.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) enum BoundScopeViolation<'db> {
    /// `def f[T: list[T]]` — the parameter is not in scope inside its own bound.
    SelfReference,
    /// `def f[S: T, T]` — PEP 695 allows a bound to name an earlier parameter, not a later one.
    LaterInList(TypeVarInstance<'db>),
    /// A legacy `TypeVar(bound=U)`, or a name no enclosing type-parameter list declares.
    OutOfScope,
}

impl BoundScopeViolation<'_> {
    pub(crate) const fn out_of_scope() -> Self {
        Self::OutOfScope
    }
}

/// Classifies every type variable `bound` names against the list `own_definition` belongs to.
///
/// A type parameter may name one that is already in scope where it is written: an earlier entry
/// in the same list, or one belonging to an enclosing type-parameter list. Because the entries of
/// a list appear in source order, "earlier" is decided by comparing offsets rather than by
/// walking the list.
///
/// `Self` is exempt. It is bound by the enclosing class rather than by the list being declared,
/// and `def method[T: Self]` is checked when the method binds its receiver.
///
/// The rule is decided in one place because two callers need the same answer for different
/// reasons: the diagnostic reports it, and [`lazy_bound`](TypeVarInstance::lazy_bound) has to
/// *drop* a bound that breaks it. Dropping matters more than the message — several consumers
/// reduce a type variable to its bound by plain recursion, so installing the mutually recursive
/// bounds of `def f[T: R, R: T]` would be a stack overflow rather than an error.
pub(crate) fn bound_scope_violation_for<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    own_definition: Definition<'db>,
    bound: Type<'db>,
) -> Option<BoundScopeViolation<'db>> {
    let program_file = own_definition.program_file(db);
    let file = own_definition.file(db);
    let own_scope = own_definition.file_scope(db);
    let index = semantic_index(db, program_file);
    let module = parsed_module(db, program_file.python_file(db)).load(db);
    let own_start = Ranged::start(&own_definition.full_range(db, &module));

    // only a type parameter has a list to be early or late in. a legacy `TypeVar(bound=U)` is
    // declared by an assignment, so there is no position for `U` to precede — and one `TypeVar`
    // object can be reused by two unrelated generics, which is why the rule cannot be relaxed
    // for it by looking at the surrounding scope instead
    let in_type_param_list = index.scope(own_scope).kind() == ScopeKind::TypeParams;

    // The enclosing lists a bound may name. A function's type and a generic callable type's,
    // `[B: Y]` in `def f[Y]() -> [B: Y](b: B) -> None`, are specialized with whatever they are
    // part of, and the bound is rewritten with them: projecting a member from `Owner[int]` applies
    // `Owner`'s specialization to the method's signature, a call of a function applies its solution
    // to the function or callable it returns, and a specialization of an alias applies to its value.
    //
    // So the walk goes out through every function and callable to the first class or alias, whose
    // own list is the last one allowed. Nothing past a class body is, since an instance of a class
    // written in a generic function does not carry that function's parameters along, and nor does
    // a nested class: naming one there would leave a variable in the bound that no specialization
    // ever reaches, and every use of the generic would fail a bound it cannot satisfy.
    let enclosing_type_params: SmallVec<[FileScopeId; 2]> = if matches!(
        index.scope(own_scope).node(),
        NodeWithScopeKind::FunctionTypeParameters(_) | NodeWithScopeKind::CallableTypeParameters(_)
    ) {
        let mut allowed = SmallVec::new();
        let mut ancestors = index.ancestor_scopes(own_scope).skip(1).peekable();
        while let Some((scope_id, scope)) = ancestors.next() {
            match scope.node() {
                NodeWithScopeKind::CallableTypeParameters(_)
                | NodeWithScopeKind::FunctionTypeParameters(_) => allowed.push(scope_id),
                NodeWithScopeKind::TypeAliasTypeParameters(_) => {
                    allowed.push(scope_id);
                    break;
                }
                // a call of the function doesn't specialize an alias written in it
                NodeWithScopeKind::TypeAlias(_) => {
                    if ancestors.peek().is_some_and(|(_, parent)| {
                        matches!(parent.node(), NodeWithScopeKind::Function(_))
                    }) {
                        break;
                    }
                }
                NodeWithScopeKind::Function(_) | NodeWithScopeKind::Lambda(_) => {}
                NodeWithScopeKind::Class(_) => {
                    if let Some((class_type_params, type_params)) = ancestors.peek()
                        && matches!(
                            type_params.node(),
                            NodeWithScopeKind::ClassTypeParameters(_)
                        )
                    {
                        allowed.push(*class_type_params);
                    }
                    break;
                }
                _ => break,
            }
        }
        allowed
    } else {
        SmallVec::new()
    };

    // the bound's own lazy attributes are not searched: a name this bound writes is a type
    // variable of its own, and what *that* variable is bounded by is its own declaration's problem
    find_over_type(db, env, bound, false, |ty| {
        let referenced = match ty {
            Type::TypeVar(bound_typevar) => bound_typevar.typevar(db),
            Type::KnownInstance(KnownInstanceType::TypeVar(typevar)) => typevar,
            _ => return None,
        };
        if referenced.is_self(db) {
            return None;
        }
        Some(match referenced.definition(db) {
            Some(definition) if definition == own_definition => BoundScopeViolation::SelfReference,
            Some(definition)
                if in_type_param_list
                    && definition.file(db) == file
                    && definition.file_scope(db) == own_scope =>
            {
                if Ranged::start(&definition.full_range(db, &module)) < own_start {
                    return None;
                }
                BoundScopeViolation::LaterInList(referenced)
            }
            Some(definition)
                if in_type_param_list
                    && definition.file(db) == file
                    && enclosing_type_params.contains(&definition.file_scope(db)) =>
            {
                return None;
            }
            _ => BoundScopeViolation::OutOfScope,
        })
    })
}

/// The cached form of [`bound_scope_violation_for`], for the callers that have to consult it
/// whenever a bound is read rather than once per definition.
#[salsa::tracked(returns(copy), cycle_result=|_, _, _, _| None, heap_size=ruff_memory_usage::heap_size)]
fn bound_scope_violation<'db>(
    db: &'db dyn Db,
    typevar: TypeVarInstance<'db>,
    bound: Type<'db>,
) -> Option<BoundScopeViolation<'db>> {
    let own_definition = typevar.definition(db)?;
    let env = ProgramEnvironment::from_definition(own_definition);
    bound_scope_violation_for(db, &env, own_definition, bound)
}

/// A numeric offset that distinguishes occurrences within a typevar binding.
///
/// Inferability is determined by membership in a [`TypeVarSet`].
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(crate) struct TypeVarNonce(u32);

// This type does not have any heap storage.
impl get_size2::GetSize for TypeVarNonce {}

/// How far a signature's typevars may be freshened past the signature it is compared against.
///
/// Freshening only has to lift one signature's typevars clear of the other's, so the distance
/// needed is the nesting of same-context generic signatures inside one comparison — a handful
/// at most in real code. It is unbounded only when a comparison reproduces itself at a greater
/// freshness, which a self-referential inferred return type does: `def f(self): return self.f`
/// makes each comparison of `f` against itself demand a signature one nonce fresher than the
/// last, so no two rounds are ever equal and no memo or cycle guard can close the loop.
pub(crate) const MAX_TYPEVAR_FRESHNESS_DELTA: u32 = 32;

impl TypeVarNonce {
    pub(crate) const NONE: Self = Self(0);
    const FIRST: Self = Self(1);

    pub(crate) const fn value(self) -> u32 {
        self.0
    }

    fn increment(self) -> Self {
        Self(
            self.0
                .checked_add(1)
                .expect("exhausted bound typevar freshness nonces"),
        )
    }

    fn add(self, delta: u32) -> Self {
        Self(
            self.0
                .checked_add(delta)
                .expect("exhausted bound typevar freshness nonces"),
        )
    }
}

/// How to distinguish a signature's binders from other occurrences of the same declaration.
#[derive(Clone, Copy, Debug, Eq, PartialEq, get_size2::GetSize)]
pub enum TypeVarFreshening<'db> {
    Offset(u32),
    Capture(BoundTypeVarIdentity<'db>),
}

/// A capture pairs the original binding context with the receiving ParamSpec's identity.
/// Repeated derivations share the same binding, even across materializations of its bounds.
///
/// TODO: Revisit why a captured parameter list carries the callback's
/// entire generic context. For example, when we match `[T]() -> list[T]`
/// against `Callable[P, list[Callable[P, int]]]`, `P` captures an empty
/// parameter list. Substituting it into `Callable[P, int]` should give
/// `() -> int`. Today we get `[T]() -> int`, even though that callable
/// never uses `T`. Comparing it again can freshen `T` indefinitely, so
/// we use the receiving ParamSpec to recognize the same binding each time.
///
/// With scoped existentials [1], we should be able to express the match
/// as "there exists a `T` such that `P = []` and `T = Callable[P, int]`".
/// Then `T` stays bound around the comparison, and substituting `P` only
/// supplies the parameters. We still need to preserve the binder when
/// forwarding the whole `[T]() -> list[T]` signature, since its return
/// type uses `T`.
///
/// [1]: https://github.com/astral-sh/ruff/pull/29027
#[salsa::interned(debug, heap_size=ruff_memory_usage::heap_size)]
struct CapturedBinding<'db> {
    #[returns(copy)]
    context: BindingContext<'db>,
    #[returns(copy)]
    paramspec: BoundTypeVarIdentity<'db>,
}

impl get_size2::GetSize for CapturedBinding<'_> {}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
enum BindingOrigin<'db> {
    Original(BindingContext<'db>),
    Captured(CapturedBinding<'db>),
}

/// Generates fresh identities when a call repeats a generic context or calls it recursively.
#[derive(Debug)]
pub(crate) struct TypeVarNonceGenerator<'db> {
    next: Cell<TypeVarNonce>,
    seen: RefCell<FxHashSet<GenericContext<'db>>>,
    call_site_scope: Option<ScopeId<'db>>,
}

impl Default for TypeVarNonceGenerator<'_> {
    fn default() -> Self {
        Self::new(None)
    }
}

impl<'db> TypeVarNonceGenerator<'db> {
    pub(crate) fn new(call_site_scope: Option<ScopeId<'db>>) -> Self {
        Self {
            next: Cell::new(TypeVarNonce::FIRST),
            seen: RefCell::default(),
            call_site_scope,
        }
    }

    pub(crate) fn should_freshen(
        &self,
        db: &'db dyn Db,
        generic_context: GenericContext<'db>,
    ) -> bool {
        // Only an unmerged context from an enclosing definition represents a recursive call.
        let matches_enclosing = self.call_site_scope.is_some_and(|scope| {
            let mut contexts = generic_context
                .variables(db)
                .map(|typevar| typevar.binding_context(db));
            let Some(first @ BindingContext::Definition(definition)) = contexts.next() else {
                return false;
            };
            let file = scope.program_file(db);
            definition.program_file(db) == file
                && contexts.all(|other| other == first)
                && enclosing_binding_contexts(db, semantic_index(db, file), scope.file_scope_id(db))
                    .any(|enclosing| enclosing == first)
        });
        matches_enclosing || !self.seen.borrow_mut().insert(generic_context)
    }

    pub(crate) fn next(&self) -> TypeVarNonce {
        let nonce = self.next.get();
        self.next.set(nonce.increment());
        nonce
    }
}

/// Returns a freshening delta if a binder would collide with an occurrence in `types`.
pub(super) fn freshening_delta<'db>(
    db: &'db dyn Db,
    types: impl IntoIterator<Item = Type<'db>>,
    generic_context: GenericContext<'db>,
) -> Option<u32> {
    struct Freshness<'a, 'db> {
        env: &'a ProgramEnvironment<'db>,
        binders: GenericContext<'db>,
        seen: TypeCollector<'db>,
        collides: Cell<bool>,
        max: Cell<TypeVarNonce>,
    }

    impl<'db> TypeVisitor<'db> for Freshness<'_, 'db> {
        fn program_environment(&self) -> &ProgramEnvironment<'db> {
            self.env
        }
        fn should_visit_lazy_type_attributes(&self) -> bool {
            false
        }

        fn visit_type_alias_type(&self, db: &'db dyn Db, alias: TypeAliasType<'db>) {
            // Separate the arguments from the definition so recursion through a growing
            // specialization cannot keep introducing new types to visit.
            walk_type_alias_arguments(db, alias, self);
            self.visit_type(db, alias.raw_value_type(db));
        }

        fn visit_recursive_type(&self, db: &'db dyn Db, recursive: RecursiveType<'db>) {
            if let Some(arguments) = recursive.arguments(db) {
                walk_specialization_types(db, arguments, self);
            }
        }

        fn visit_type(&self, db: &'db dyn Db, ty: Type<'db>) {
            if let Type::TypeVar(var) = ty {
                let id = var.identity(db);
                if self.binders.contains(db, id) {
                    self.collides.set(true);
                } else if !self.binders.variables(db).any(|binder| {
                    binder.identity(db).binder_without_offset() == id.binder_without_offset()
                }) {
                    return;
                }
                self.max.set(self.max.get().max(id.freshness));
            } else {
                walk_type_with_recursion_guard(db, ty, self, &self.seen);
            }
        }
    }

    let env = ProgramEnvironment::from_program(generic_context.program(db));
    let visitor = Freshness {
        env: &env,
        binders: generic_context,
        seen: TypeCollector::default(),
        collides: Cell::new(false),
        max: Cell::new(TypeVarNonce::NONE),
    };
    for ty in types {
        visitor.visit_type(db, ty);
    }
    visitor
        .collides
        .get()
        .then(|| visitor.max.get().increment().value())
}

/// A type variable that has been bound to a generic context, and which can be specialized to a
/// concrete type.
#[salsa::interned(
    debug,
    constructor = new_internal,
    heap_size = ruff_memory_usage::heap_size
)]
pub struct BoundTypeVarInstance<'db> {
    #[returns(copy)]
    pub typevar: TypeVarInstance<'db>,
    // This duplicates the source-level identity accessible through `typevar`, but keeps
    // `identity()` to a single interned-field read. Storing only the occurrence-specific fields
    // and reconstructing the full identity regresses hot-path project benchmarks.
    #[returns(copy)]
    identity_inner: BoundTypeVarIdentity<'db>,
}

// The Salsa heap is tracked separately.
impl get_size2::GetSize for BoundTypeVarInstance<'_> {}

impl<'db> Type<'db> {
    /// basedpython: this type with `Unknown` in place of every type variable it mentions.
    pub(super) fn with_unknown_typevars(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Self {
        self.free_typevars(db, env)
            .0
            .iter(db)
            .fold(self, |ty, typevar| {
                ty.substitute_one_typevar(db, env, typevar, Type::unknown(), AliasPolicy::Preserve)
            })
    }
}

impl<'db> BoundTypeVarInstance<'db> {
    pub(crate) fn new(
        db: &'db dyn Db,
        typevar: TypeVarInstance<'db>,
        binding_context: BindingContext<'db>,
        paramspec_attr: Option<ParamSpecAttrKind>,
        freshness: TypeVarNonce,
    ) -> Self {
        let identity = BoundTypeVarIdentity {
            identity: typevar.identity(db),
            origin: BindingOrigin::Original(binding_context),
            paramspec_attr,
            freshness,
        };
        Self::new_internal(db, typevar, identity)
    }

    pub(super) fn binding_context(self, db: &'db dyn Db) -> BindingContext<'db> {
        self.identity(db).binding_context(db)
    }

    pub(super) fn paramspec_attr(self, db: &'db dyn Db) -> Option<ParamSpecAttrKind> {
        self.identity(db).paramspec_attr
    }

    pub(super) fn with_typevar(self, db: &'db dyn Db, typevar: TypeVarInstance<'db>) -> Self {
        let identity = BoundTypeVarIdentity {
            identity: typevar.identity(db),
            ..self.identity(db)
        };
        Self::new_internal(db, typevar, identity)
    }

    /// basedpython: the same occurrence bound by `binding_context` instead, as a stub function's
    /// type variable is when the runtime function it describes becomes generic over it
    pub(super) fn with_binding_context(
        self,
        db: &'db dyn Db,
        binding_context: BindingContext<'db>,
    ) -> Self {
        let identity = BoundTypeVarIdentity {
            origin: BindingOrigin::Original(binding_context),
            ..self.identity(db)
        };
        Self::new_internal(db, self.typevar(db), identity)
    }

    pub(crate) fn with_name_suffix(self, db: &'db dyn Db, suffix: &str) -> Self {
        self.with_typevar(db, self.typevar(db).with_name_suffix(db, suffix))
    }

    /// Get the identity of this bound typevar occurrence.
    ///
    /// The identity is preserved when materializing bounds and constraints.
    pub(crate) fn identity(self, db: &'db dyn Db) -> BoundTypeVarIdentity<'db> {
        self.identity_inner(db)
    }

    /// Whether `self` and `other` are the same occurrence of a typevar: the same typevar bound
    /// by the same scope, whatever their bounds or constraints have been materialized to.
    pub fn is_same_occurrence(self, db: &'db dyn Db, other: Self) -> bool {
        self.identity(db) == other.identity(db)
    }

    pub fn name(self, db: &'db dyn Db) -> &'db Name {
        self.typevar(db).name(db)
    }

    pub(crate) fn kind(self, db: &'db dyn Db) -> TypeVarKind<'db> {
        self.identity(db).kind(db)
    }

    /// The type argument to use when this parameter has an unknown value.
    pub(super) fn unknown_value(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Type<'db> {
        match self.kind(db) {
            TypeVarKind::LegacyTypeVarTuple | TypeVarKind::Pep695TypeVarTuple => {
                Type::homogeneous_tuple(db, env, Type::unknown())
            }
            TypeVarKind::LegacyParamSpec
            | TypeVarKind::Pep695ParamSpec
            | TypeVarKind::Pep695KeywordVariadic => {
                Type::paramspec_value_callable(db, Parameters::unknown())
            }
            _ => Type::unknown(),
        }
    }

    pub(crate) fn domain(self, db: &'db dyn Db) -> TypeVarDomain {
        let identity = self.identity(db);
        let kind = identity.kind(db);
        // basedpython: a keyword-variadic pack is specialized by a parameter list too, stored
        // the way a `ParamSpec`'s is
        if kind.is_parameter_pack() && identity.paramspec_attr.is_none() {
            TypeVarDomain::ParameterSignature
        } else if kind.is_typevartuple() {
            TypeVarDomain::TypeTuple
        } else {
            TypeVarDomain::Type
        }
    }

    pub(crate) fn is_paramspec(self, db: &'db dyn Db) -> bool {
        self.kind(db).is_paramspec()
    }

    pub(crate) fn is_keyword_variadic(self, db: &'db dyn Db) -> bool {
        self.kind(db).is_keyword_variadic()
    }

    pub(crate) fn is_parameter_pack(self, db: &'db dyn Db) -> bool {
        self.kind(db).is_parameter_pack()
    }

    pub(crate) fn is_typevartuple(self, db: &'db dyn Db) -> bool {
        self.kind(db).is_typevartuple()
    }

    pub fn is_typing_self(self, db: &'db dyn Db) -> bool {
        self.kind(db).is_typing_self()
    }

    /// Returns the bounds or constraints of this typevar. If the typevar is unbounded, returns
    /// `object` as its upper bound.
    pub(crate) fn require_bound_or_constraints(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> TypeVarBoundOrConstraints<'db> {
        self.typevar(db)
            .bound_or_constraints(db, env)
            .unwrap_or_else(|| TypeVarBoundOrConstraints::UpperBound(self.domain(db).top(db)))
    }

    /// Whether every valid specialization of this variable is also valid for `other`.
    pub(super) fn can_specialize_typevar(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        other: Self,
    ) -> bool {
        if self == other {
            return true;
        }
        if self.domain(db) != other.domain(db) {
            return false;
        }
        match other.typevar(db).bound_or_constraints(db, env) {
            None => true,
            Some(TypeVarBoundOrConstraints::UpperBound(bound)) => {
                // For example, `list[int]` is permitted by a `list[Any]` bound.
                Type::TypeVar(self).is_subtype_of(db, env, bound.top_materialization(db, env))
            }
            Some(TypeVarBoundOrConstraints::Constraints(allowed)) => {
                let Some(TypeVarBoundOrConstraints::Constraints(actual)) =
                    self.typevar(db).bound_or_constraints(db, env)
                else {
                    return false;
                };
                actual.is_subset_of(db, env, allowed)
            }
        }
    }

    /// Returns a new bound typevar instance with the given `ParamSpec` attribute set.
    ///
    /// This method will also set an appropriate upper bound on the typevar, based on the
    /// attribute kind. For `P.args`, the upper bound will be `tuple[object, ...]`, and for
    /// `P.kwargs`, the upper bound will be `Top[dict[str, Any]]`.
    ///
    /// It's the caller's responsibility to ensure that this method is only called on a parameter
    /// pack. basedpython's keyword-variadic packs have no source-level `.args`/`.kwargs`, but
    /// they share the unspecialized placeholder built by [`Parameters::paramspec`], which is
    /// spelled with these components.
    ///
    /// [`Parameters::paramspec`]: crate::types::Parameters::paramspec
    pub(crate) fn with_paramspec_attr(self, db: &'db dyn Db, kind: ParamSpecAttrKind) -> Self {
        debug_assert!(
            self.is_parameter_pack(db),
            "Expected a parameter pack, got {:?}",
            self.kind(db)
        );

        let env = ProgramEnvironment::from_program(self.binding_context(db).program(db));
        // basedpython: `**K: int` bounds each value of the pack
        let value_bound = self
            .typevar(db)
            .pack_bound(db, &env)
            .filter(|_| self.is_keyword_variadic(db) && !self.typevar(db).has_whole_pack_bound(db));
        let value = value_bound.map_or(Type::any(), |bound| {
            IntersectionType::from_two_elements(db, &env, Type::any(), bound)
        });
        let upper_bound = TypeVarBoundOrConstraints::UpperBound(match kind {
            ParamSpecAttrKind::Args => Type::homogeneous_tuple(db, &env, Type::object()),
            ParamSpecAttrKind::Kwargs => KnownClass::Dict
                .to_specialized_instance(db, &env, &[KnownClass::Str.to_instance(db, &env), value])
                .top_materialization(db, &env),
        });

        let typevar = self.typevar(db);
        let typevar = TypeVarInstance::new(
            db,
            typevar.identity(db),
            Some(if self.is_keyword_variadic(db) {
                let declared = match typevar._bound_or_constraints(db) {
                    Some(TypeVarBoundOrConstraintsEvaluation::LazyUpperBound) => {
                        Some(DeclaredPackBound::Lazy)
                    }
                    Some(TypeVarBoundOrConstraintsEvaluation::Eager(
                        TypeVarBoundOrConstraints::UpperBound(bound),
                    )) => Some(DeclaredPackBound::Eager(bound)),
                    Some(TypeVarBoundOrConstraintsEvaluation::PackComponent(_, declared)) => {
                        declared
                    }
                    _ => None,
                };
                TypeVarBoundOrConstraintsEvaluation::PackComponent(upper_bound, declared)
            } else {
                TypeVarBoundOrConstraintsEvaluation::Eager(upper_bound)
            }),
            None, // `P.args` and `P.kwargs` have no lower bound
            typevar.explicit_variance(db),
            None, // `P.args` and `P.kwargs` cannot have defaults even though `P` can
        );

        let mut identity = self.identity(db);
        identity.paramspec_attr = Some(kind);
        Self::new_internal(db, typevar, identity)
    }

    /// basedpython: whether a declared bound of this type variable names `other`, as that of `R`
    /// names `T` in `def f[T, R: T]`.
    pub(super) fn declared_bounds_name(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        other: BoundTypeVarInstance<'db>,
    ) -> bool {
        let typevar = self.typevar(db);
        if !typevar.bound_mentions_typevars(db) {
            return false;
        }
        // a bound names a parameter pack through its `args` and `kwargs`
        let whole = |typevar: BoundTypeVarInstance<'db>| {
            if typevar.is_parameter_pack(db) {
                typevar.without_paramspec_attr(db)
            } else {
                typevar
            }
        };
        let names = |bound: Type<'db>| {
            any_over_type(
                db,
                env,
                bound,
                false,
                |ty| matches!(ty, Type::TypeVar(named) if whole(named).is_same_typevar_as(db, whole(other))),
            )
        };
        typevar.upper_bound(db, env).is_some_and(names)
            || typevar.lower_bound(db).is_some_and(names)
    }

    /// basedpython: whether `ty` is outside the bound, the constraints or the bound range this type
    /// variable is declared with, whatever the type variables they name turn out to be.
    pub(super) fn declaration_rules_out(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        ty: Type<'db>,
    ) -> bool {
        // a pack's bound is about its members, and is checked where the pack is specialized
        if !matches!(self.domain(db), TypeVarDomain::Type) {
            return false;
        }
        let typevar = self.typevar(db);
        let above = match typevar.bound_or_constraints(db, env) {
            None => false,
            Some(TypeVarBoundOrConstraints::UpperBound(bound)) => {
                !ty.is_assignable_to(db, env, bound.with_unknown_typevars(db, env))
            }
            Some(TypeVarBoundOrConstraints::Constraints(constraints)) => {
                !constraints.elements(db).iter().any(|constraint| {
                    ty.is_assignable_to(db, env, constraint.with_unknown_typevars(db, env))
                })
            }
        };
        above
            || typevar.lower_bound(db).is_some_and(|lower| {
                !lower
                    .with_unknown_typevars(db, env)
                    .is_assignable_to(db, env, ty)
            })
    }

    /// basedpython: the types this type variable's declaration allows that are the closest to
    /// `ty`, which it rules out: each constraint, or the ends of its bound and the part of `ty`
    /// inside them.
    pub(super) fn declared_alternatives(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        ty: Type<'db>,
    ) -> Vec<Type<'db>> {
        let typevar = self.typevar(db);
        let lower = typevar
            .lower_bound(db)
            .map(|lower| lower.with_unknown_typevars(db, env));
        let mut alternatives = match typevar.bound_or_constraints(db, env) {
            None => vec![],
            Some(TypeVarBoundOrConstraints::UpperBound(bound)) => {
                let bound = bound.with_unknown_typevars(db, env);
                vec![
                    IntersectionType::from_two_elements(db, env, ty, bound),
                    bound,
                ]
            }
            Some(TypeVarBoundOrConstraints::Constraints(constraints)) => {
                constraints.elements(db).to_vec()
            }
        };
        if let Some(lower) = lower {
            alternatives.push(UnionType::from_two_elements(db, env, ty, lower));
            alternatives.push(lower);
        }
        alternatives.retain(|alternative| {
            !alternative.is_never() && !self.declaration_rules_out(db, env, *alternative)
        });
        alternatives
    }

    /// Returns a new bound typevar instance without any `ParamSpec` attribute set.
    ///
    /// This method will also remove any upper bound that was set by `with_paramspec_attr`. This
    /// means that the returned typevar will have no upper bound or constraints.
    ///
    /// It's the caller's responsibility to ensure that this method is only called on a `ParamSpec`
    /// type variable.
    pub(crate) fn without_paramspec_attr(self, db: &'db dyn Db) -> Self {
        debug_assert!(
            self.is_parameter_pack(db),
            "Expected a parameter pack, got {:?}",
            self.kind(db)
        );

        if self.is_keyword_variadic(db) && self.paramspec_attr(db).is_none() {
            return self;
        }

        let typevar = self.typevar(db);
        Self::new_internal(
            db,
            TypeVarInstance::new(
                db,
                typevar.identity(db),
                // Remove the upper bound set by `with_paramspec_attr`
                match typevar._bound_or_constraints(db) {
                    Some(TypeVarBoundOrConstraintsEvaluation::PackComponent(_, declared)) => {
                        declared.map(|declared| match declared {
                            DeclaredPackBound::Lazy => {
                                TypeVarBoundOrConstraintsEvaluation::LazyUpperBound
                            }
                            DeclaredPackBound::Eager(bound) => {
                                TypeVarBoundOrConstraints::UpperBound(bound).into()
                            }
                        })
                    }
                    _ => None,
                },
                None, // _lower_bound
                typevar.explicit_variance(db),
                None, // `P.args` and `P.kwargs` cannot have defaults even though `P` can
            ),
            self.identity(db).binder(),
        )
    }

    /// Returns whether two bound typevars represent the same occurrence, regardless of e.g.
    /// differences in their bounds or constraints due to materialization.
    pub(crate) fn is_same_typevar_as(self, db: &'db dyn Db, other: Self) -> bool {
        self == other || self.identity(db) == other.identity(db)
    }

    /// basedpython: returns whether two bound typevars are occurrences of the same parameter —
    /// the same declaration in the same binding context — whatever freshness each carries.
    ///
    /// A call into a generic function binds a fresh occurrence of its type parameters, so what
    /// the call solves is keyed on that occurrence rather than on the source-level one the
    /// function's own types are written in.
    pub(crate) fn is_occurrence_of_same_parameter(self, db: &'db dyn Db, other: Self) -> bool {
        let (this, other) = (self.identity(db), other.identity(db));
        this.identity == other.identity
            && this.binding_context(db) == other.binding_context(db)
            && this.paramspec_attr == other.paramspec_attr
    }

    /// Create a new PEP 695 type variable that can be used in signatures
    /// of synthetic generic functions.
    pub(crate) fn synthetic(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        name: Name,
        variance: TypeVarVariance,
    ) -> Self {
        let identity = TypeVarIdentity::new(
            db,
            name,
            None, // definition
            TypeVarKind::Pep695TypeVar,
        );
        let typevar = TypeVarInstance::new(
            db,
            identity,
            None, // _bound_or_constraints
            None, // _lower_bound
            Some(variance),
            None, // _default
        );
        Self::new(
            db,
            typevar,
            BindingContext::Synthetic(env.program(db)),
            None,
            TypeVarNonce::NONE,
        )
    }

    /// basedpython: the argument that the `_` at `node` leaves out, for whatever completes the
    /// type to give
    pub(crate) fn hole(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        file: File,
        node: NodeIndex,
    ) -> Self {
        let identity = TypeVarIdentity::new(
            db,
            Name::new_static("_"),
            None, // definition
            TypeVarKind::Hole { file, node },
        );
        let typevar = TypeVarInstance::new(
            db,
            identity,
            None, // _bound_or_constraints
            None, // _lower_bound
            Some(TypeVarVariance::Invariant),
            None, // _default
        );
        Self::new(
            db,
            typevar,
            BindingContext::Synthetic(env.program(db)),
            None,
            TypeVarNonce::NONE,
        )
    }

    pub(crate) fn is_hole(self, db: &'db dyn Db) -> bool {
        matches!(self.kind(db), TypeVarKind::Hole { .. })
    }

    /// basedpython: this hole as the argument for a type parameter with the given bounds
    pub(crate) fn with_hole_bounds(
        self,
        db: &'db dyn Db,
        bound_or_constraints: Option<TypeVarBoundOrConstraints<'db>>,
        lower_bound: Option<Type<'db>>,
    ) -> Self {
        let typevar = self.typevar(db);
        Self::new(
            db,
            TypeVarInstance::new(
                db,
                typevar.identity(db),
                bound_or_constraints.map(Into::into),
                lower_bound.map(Into::into),
                Some(TypeVarVariance::Invariant),
                None, // _default
            ),
            self.binding_context(db),
            None,
            self.identity(db).freshness,
        )
    }

    /// Create a synthetic `Self` type variable with the given origin and upper bound.
    ///
    /// The origin is separate from the upper bound so that specializing or materializing the
    /// bound does not change the source identity.
    pub(crate) fn synthetic_self(
        db: &'db dyn Db,
        origin: SelfTypeVarOrigin<'db>,
        upper_bound: Type<'db>,
        binding_context: BindingContext<'db>,
    ) -> Self {
        let identity = TypeVarIdentity::new(
            db,
            Name::new_static("Self"),
            None, // definition
            TypeVarKind::TypingSelf { origin },
        );
        let typevar = TypeVarInstance::new(
            db,
            identity,
            Some(TypeVarBoundOrConstraints::UpperBound(upper_bound).into()),
            None, // _lower_bound
            Some(TypeVarVariance::Invariant),
            None, // _default
        );
        Self::new(db, typevar, binding_context, None, TypeVarNonce::NONE)
    }

    /// Applies a specialization to this occurrence's declared upper bound or constraints, if any.
    fn apply_specialization_to_bound_or_constraints(
        self,
        db: &'db dyn Db,
        specialization: Specialization<'db>,
        env: &ProgramEnvironment<'db>,
    ) -> Self {
        let mapping =
            TypeMapping::ApplySpecialization(ApplySpecialization::specialization(specialization));
        let visitor = ApplyTypeMappingVisitor::new(env);
        // basedpython: substituting into `C[T]` rebuilds the specialization from the
        // arguments alone, which loses the use-site projection the receiver was written
        // with. `Self` stands for that receiver, so it has to keep the same view of it —
        // otherwise the receiver fails its own `Self` bound at every call.
        let projections = specialization.projections(db);
        self.map_bound_or_constraints(db, |original| {
            let bound = original?.apply_type_mapping_impl(db, env, &mapping, &visitor);
            Some(match bound {
                TypeVarBoundOrConstraints::UpperBound(bound) => {
                    TypeVarBoundOrConstraints::UpperBound(bound.with_use_site_projections(
                        db,
                        env,
                        projections,
                    ))
                }
                TypeVarBoundOrConstraints::Constraints(constraints) => {
                    let projected: Vec<_> = constraints
                        .elements(db)
                        .iter()
                        .map(|constraint| {
                            constraint.with_use_site_projections(db, env, projections)
                        })
                        .collect();
                    TypeVarBoundOrConstraints::Constraints(TypeVarConstraints::new(
                        db,
                        projected.as_slice(),
                    ))
                }
            })
        })
    }

    /// Returns an identical type variable with its `TypeVarBoundOrConstraints` mapped by the
    /// provided closure.
    pub(crate) fn map_bound_or_constraints(
        self,
        db: &'db dyn Db,
        f: impl FnOnce(Option<TypeVarBoundOrConstraints<'db>>) -> Option<TypeVarBoundOrConstraints<'db>>,
    ) -> Self {
        let env = ProgramEnvironment::from_program(self.binding_context(db).program(db));
        let typevar = self.typevar(db);
        let original_bound_or_constraints = typevar.bound_or_constraints(db, &env);
        let bound_or_constraints = f(original_bound_or_constraints);
        if bound_or_constraints == original_bound_or_constraints {
            return self;
        }
        let typevar = TypeVarInstance::new(
            db,
            typevar.identity(db),
            // `bound_or_constraints` hides an ordinary bound of a pack
            bound_or_constraints.map(|bound| {
                if typevar.is_pack(db) {
                    TypeVarBoundOrConstraintsEvaluation::PackComponent(bound, None)
                } else {
                    TypeVarBoundOrConstraintsEvaluation::Eager(bound)
                }
            }),
            typevar._lower_bound(db),
            typevar.explicit_variance(db),
            typevar._default(db),
        );

        self.with_typevar(db, typevar)
    }

    pub(crate) fn variance_with_polarity(
        self,
        db: &'db dyn Db,
        polarity: TypeVarVariance,
    ) -> TypeVarVariance {
        let _span = tracing::trace_span!("variance_with_polarity").entered();

        match self.typevar(db).explicit_variance(db) {
            Some(explicit_variance) => explicit_variance.compose(polarity),
            None => match self.binding_context(db) {
                BindingContext::Definition(definition) => polarity.compose_thunk(|| {
                    let env = ProgramEnvironment::from_definition(definition);
                    let binding_ty = binding_type(db, definition);
                    // basedpython: a reified class parameter is part of what the
                    // instance *is* — the program can read the type argument back
                    // and test for it — so two specializations of the class match
                    // only when they were given the same argument. that is what
                    // invariance says, and inferring anything wider would let a
                    // construction solve the parameter to something the instance
                    // then reports it was never built with
                    if self.reifies_on(db, binding_ty) {
                        return TypeVarVariance::Invariant;
                    }
                    match binding_ty
                        .variance_of(db, &env, self.identity(db))
                        .evaluate(db)
                    {
                        // when both directions are valid, the typing spec selects covariance. it
                        // says so of a parameter the class never mentions. a parameter only a
                        // private member mentions really is used, so its inferred bivariance
                        // stands, and so does that of one nothing reads at all under
                        // `bivariant-unused-type-parameters`
                        TypeVarVariance::Bivariant
                            if binding_ty
                                .as_class_literal()
                                .and_then(ClassLiteral::as_static)
                                .is_none_or(|class| {
                                    class.typevar_is_unused(db, self.identity(db))
                                })
                                && !(db
                                    .analysis_settings(definition.file(db))
                                    .bivariant_unused_type_parameters
                                    && self.typevar(db).is_unread_type_param(db)) =>
                        {
                            TypeVarVariance::Covariant
                        }
                        variance => variance,
                    }
                }),
                BindingContext::Synthetic(_) => TypeVarVariance::Invariant,
            },
        }
    }

    pub fn variance(self, db: &'db dyn Db) -> TypeVarVariance {
        self.variance_with_polarity(db, TypeVarVariance::Covariant)
    }

    /// basedpython: whether this is a class's type parameter that inference concludes is
    /// bivariant: one nothing mentions, or one only a private member mentions.
    ///
    /// Either way the class was given a type argument that no relation can observe. A solve that
    /// has to read that argument back gets nothing if it skips the position, so inference reads
    /// this to know there is an argument to recover. A declared variance is never bivariant, and
    /// only a class carries a type argument a solve reads back.
    pub(crate) fn is_inferred_bivariant(self, db: &'db dyn Db) -> bool {
        let BindingContext::Definition(definition) = self.binding_context(db) else {
            return false;
        };
        self.typevar(db).explicit_variance(db).is_none()
            && self.variance(db) == TypeVarVariance::Bivariant
            && binding_type(db, definition)
                .as_class_literal()
                .and_then(ClassLiteral::as_static)
                .is_some()
    }

    /// basedpython: the variance a *solve* should read at this parameter's position.
    ///
    /// A bivariant position relates nothing, so descending into one recovers no type argument.
    /// That is the wrong answer for a class's parameter that is
    /// [inferred bivariant](Self::is_inferred_bivariant): the class was given an argument there,
    /// and reading it covariantly is what recovers it.
    ///
    /// Reading it is only free while it cannot make the call stricter, and it stops being free as
    /// soon as the variable being solved has a domain. `C[str]` and `C[int]` are mutually
    /// assignable when nothing reads `C`'s parameter, or only a private member does, so every argument
    /// is a valid solution — but recovering `str` for a `U: int` and then measuring it against that
    /// bound rejects a call the checker elsewhere says is fine. A bounded or constrained target
    /// therefore keeps the bivariant reading and is left to ordinary inference.
    pub(crate) fn solving_variance_with_polarity(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        polarity: TypeVarVariance,
        target: Type<'db>,
    ) -> TypeVarVariance {
        let variance = polarity.compose_thunk(|| specialization_variance(db, self));
        if variance == TypeVarVariance::Bivariant
            && self.is_inferred_bivariant(db)
            && !any_over_type(db, env, target, false, |ty| {
                matches!(ty, Type::TypeVar(target_typevar)
                    if target_typevar.typevar(db).bound_or_constraints(db, env).is_some())
            })
        {
            // composing the polarity with covariance leaves the polarity itself
            polarity
        } else {
            variance
        }
    }

    /// basedpython: whether this is a type parameter of a class that reifies it,
    /// so the type argument is a runtime property of every instance rather than
    /// something erased at construction.
    pub(crate) fn is_reified_class_typevar(self, db: &'db dyn Db) -> bool {
        let BindingContext::Definition(definition) = self.binding_context(db) else {
            return false;
        };
        self.reifies_on(db, binding_type(db, definition))
    }

    /// [`is_reified_class_typevar`](Self::is_reified_class_typevar) for a caller
    /// that already has the binding's type in hand.
    fn reifies_on(self, db: &'db dyn Db, binding_ty: Type<'db>) -> bool {
        binding_ty
            .as_class_literal()
            .and_then(ClassLiteral::as_static)
            .is_some_and(|class| {
                class
                    .reified_type_params(db)
                    .contains(self.typevar(db).name(db))
            })
    }

    /// The variance of this type variable at the position it is bound.
    ///
    /// A declared variance only says something about a generic *class*: it fixes how two
    /// specializations of that class relate. A type variable bound to a function has no such
    /// relation to declare, and a legacy `TypeVar("T")` is nevertheless invariant by python's own
    /// rules, so the declaration is read past and the type variable's position within the
    /// function's own signature answers instead. This keeps `def f[T]() -> T` and its legacy
    /// spelling saying the same thing.
    pub(crate) fn positional_variance(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> TypeVarVariance {
        let BindingContext::Definition(definition) = self.binding_context(db) else {
            return self.variance(db);
        };
        let binding_ty = binding_type(db, definition);
        if binding_ty.is_function_literal() {
            return binding_ty
                .with_polarity(TypeVarVariance::Covariant)
                .variance_of(db, env, self.identity(db))
                .evaluate(db);
        }
        self.variance(db)
    }

    /// basedpython: whether this type parameter belongs to a class rather than to a
    /// function.
    ///
    /// A class type parameter left unsolved by a call is the specialization of the
    /// instance that call builds, and nothing else: the class type parameters of a
    /// method are already fixed by the receiver before the method is bound.
    pub(crate) fn binds_class_specialization(self, db: &'db dyn Db) -> bool {
        let BindingContext::Definition(definition) = self.binding_context(db) else {
            return false;
        };
        binding_type(db, definition).is_class_literal()
    }

    /// basedpython: whether this type parameter belongs to a function.
    ///
    /// Such a parameter has no variance to speak of: a specialized function is compared as the
    /// plain callable it becomes, so nothing ever relates `f[A]` to `f[B]` through it.
    pub fn binds_function(self, db: &'db dyn Db) -> bool {
        let BindingContext::Definition(definition) = self.binding_context(db) else {
            return false;
        };
        binding_type(db, definition).is_function_literal()
    }

    /// basedpython: whether this parameter is declared `in out` on a class whose
    /// body never writes through it.
    ///
    /// Declared variance and literal widening answer different questions.
    /// `in out T` pins the *subtyping* relation between specializations, and
    /// pins it deliberately — it is not the bare `T` beside it, whose variance
    /// is inferred from the body. Widening asks something else: whether a write
    /// can reach the parameter, so that a later write of a different type would
    /// conflict with the literal the first one happened to have. A class that
    /// only takes `T` in `__init__` has no such write under either spelling, so
    /// the literal stands under both — that the declaration also seals the
    /// subtyping relation is beside the point.
    ///
    /// The inferred variance is what answers the write question, which is why
    /// it is consulted here rather than the declared one.
    ///
    /// Confined to `.by`, since `in out` is its syntax. A legacy `TypeVar("T")`
    /// is invariant under python's own rules, and refining that would change
    /// what a `.py` file means.
    pub(crate) fn is_declared_invariant_but_never_written(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> bool {
        if self.typevar(db).explicit_variance(db) != Some(TypeVarVariance::Invariant) {
            return false;
        }
        let BindingContext::Definition(definition) = self.binding_context(db) else {
            return false;
        };
        if !definition.file(db).source_type(db).is_basedpython() {
            return false;
        }
        binding_type(db, definition)
            .with_polarity(TypeVarVariance::Covariant)
            .variance_of(db, env, self.identity(db))
            .evaluate(db)
            .is_covariant()
    }

    /// Whether a literal type solved for this type parameter has to widen before it can be part
    /// of an inferred declaration.
    ///
    /// Only an invariant or contravariant parameter does: it is written through, so a later write
    /// of a different type would conflict with the one the first write happened to have. Nothing
    /// writes through a covariant parameter (and nothing reads a bivariant one), so the literal
    /// stands. This mirrors how promotion descends into an already-built specialization.
    pub(crate) fn widens_literal_solutions(self, db: &'db dyn Db) -> bool {
        !self.variance(db).is_covariant()
    }

    pub(super) fn apply_type_mapping_impl<'a>(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        type_mapping: &TypeMapping<'a, 'db>,
        visitor: &ApplyTypeMappingVisitor<'_, 'db>,
    ) -> Type<'db> {
        let mapped_specialization_type =
            |specialization: &ApplySpecialization<'a, 'db>| -> Option<Type<'db>> {
                let attr = self.paramspec_attr(db);
                let typevar = if self.is_paramspec(db) || attr.is_some() {
                    self.without_paramspec_attr(db)
                } else {
                    self
                };
                specialization.get(db, typevar).map(|ty| {
                    if let Some(attr) = attr
                        && let Type::TypeVar(typevar) = ty
                        && typevar.is_parameter_pack(db)
                    {
                        return Type::TypeVar(typevar.with_paramspec_attr(db, attr));
                    }
                    if attr.is_some() && self.is_keyword_variadic(db) {
                        return ty.keyword_pack_mapping(db, env);
                    }
                    ty
                })
            };

        let possibly_apply_to_self = |specialization: &ApplySpecialization<'a, 'db>| {
            if self.typevar(db).is_self(db)
                && specialization.specialize_self_domain()
                && let Some(specialization) = specialization.as_specialization(db)
            {
                // Bound specialization always starts a separate traversal using only the
                // enclosing environment, so its result is independent of the mapping mode.
                if let Some(cached) = visitor.specialized_self.get()
                    && cached.original == self
                    && cached.specialization == specialization
                {
                    return Type::TypeVar(cached.result);
                }
                let result = self.apply_specialization_to_bound_or_constraints(
                    db,
                    specialization,
                    visitor.env,
                );
                visitor.specialized_self.set(Some(super::SpecializedSelf {
                    original: self,
                    specialization,
                    result,
                }));
                return Type::TypeVar(result);
            }
            // a type variable the specialization does not name can still be bounded by one it
            // does — `class Owner[T]: def narrow[U: T]`, projected from an `Owner[int]`. the
            // bound is read off the variable wherever it turns up, so the variable itself has to
            // carry the substituted bound
            if self.typevar(db).bound_mentions_typevars(db) {
                return Type::TypeVar(self.with_mapped_bound_and_default(
                    db,
                    env,
                    self.identity(db),
                    type_mapping,
                    visitor,
                ));
            }
            Type::TypeVar(self)
        };

        match type_mapping {
            TypeMapping::ApplySpecialization(specialization) => {
                mapped_specialization_type(specialization)
                    .unwrap_or_else(|| possibly_apply_to_self(specialization))
            }
            TypeMapping::ProjectUseSiteVariance {
                specialization,
                position,
            } => {
                use crate::types::TypeVarVariance;
                use ruff_python_ast::helpers::UseSiteVariance;

                let Some(value) = mapped_specialization_type(specialization) else {
                    // a projected mapping still crosses the member boundary, so a retained `Self`
                    // has to have its domain rewritten here exactly as it would without projections
                    return possibly_apply_to_self(specialization);
                };
                let projection = specialization
                    .as_specialization(db)
                    .and_then(|specialization| specialization.projection_for(db, self));
                match projection {
                    None | Some(UseSiteVariance::InOut) => value,
                    // an invariant or bivariant occurrence (e.g. the element of a
                    // returned `list[T]`) is sealed: it takes the value unchanged,
                    // in neither the read nor the write direction
                    _ if !matches!(
                        position,
                        TypeVarVariance::Covariant | TypeVarVariance::Contravariant
                    ) =>
                    {
                        value
                    }
                    // `out`: covariant (read) yields the value; contravariant
                    // (write) yields `Never`, so no argument can be written
                    Some(UseSiteVariance::Out) => {
                        if matches!(position, TypeVarVariance::Contravariant) {
                            Type::Never
                        } else {
                            value
                        }
                    }
                    // `in`: contravariant (write) yields the value; covariant
                    // (read) projects through to `object`
                    Some(UseSiteVariance::In) => {
                        if matches!(position, TypeVarVariance::Contravariant) {
                            value
                        } else {
                            Type::object()
                        }
                    }
                }
            }
            TypeMapping::ApplySpecializationWithMaterialization {
                specialization,
                materialization_kind,
            } => mapped_specialization_type(specialization)
                .map(|mapped| {
                    // Only materialize if the specialization actually substituted this
                    // typevar with a different type. A typevar that maps back to itself
                    // hasn't been substituted and should not be materialized.
                    if mapped == Type::TypeVar(self) {
                        mapped
                    } else {
                        let env = visitor.env;
                        // Materialization uses a different mapping mode. Reuse of the outer
                        // visitor can incorrectly hit a cache entry from specialization.
                        let materialization_visitor = visitor.for_new_materialization_root();
                        let materialized = mapped.materialize(
                            db,
                            env,
                            *materialization_kind,
                            &materialization_visitor,
                        );

                        if *materialization_kind == MaterializationKind::Top
                            && !materialization_visitor.is_equivalent_to_materialization(
                                db,
                                mapped,
                                materialized,
                            )
                            && let Some(upper_bound) = self.top_materialized_upper_bound(db)
                        {
                            IntersectionType::from_two_elements(db, env, materialized, upper_bound)
                        } else {
                            materialized
                        }
                    }
                })
                .unwrap_or_else(|| possibly_apply_to_self(specialization)),
            TypeMapping::BindSelf(binding) => {
                if binding.should_bind(db, self) {
                    binding.self_type()
                } else if self.bounds_mention_self(db, env) {
                    // a type variable can be bounded by `Self` (`def method[T: Self]`). that bound
                    // only constrains anything once its `Self` has been bound to the receiver too
                    Type::TypeVar(self.with_mapped_bound_and_default(
                        db,
                        env,
                        self.identity(db),
                        type_mapping,
                        visitor,
                    ))
                } else {
                    Type::TypeVar(self)
                }
            }
            TypeMapping::ReplaceSelf {
                new_origin,
                new_upper_bound,
            } => {
                if self.typevar(db).is_self(db) {
                    Type::TypeVar(BoundTypeVarInstance::synthetic_self(
                        db,
                        *new_origin,
                        *new_upper_bound,
                        self.binding_context(db),
                    ))
                } else {
                    Type::TypeVar(self)
                }
            }
            TypeMapping::FreshenBoundTypeVars {
                generic_context,
                freshening,
            } => visitor.visit(db, Type::TypeVar(self), type_mapping, || {
                let mut identity = self.identity(db);
                if generic_context.contains(db, identity) && !self.is_keyword_variadic(db) {
                    identity.freshen(db, *freshening);
                }
                // Bounds and defaults can mention this context's typevars even when the
                // typevar itself belongs to another context.
                Type::TypeVar(self.with_mapped_bound_and_default(
                    db,
                    env,
                    identity,
                    type_mapping,
                    visitor,
                ))
            }),
            TypeMapping::Promote(..)
            | TypeMapping::ReplaceParameterDefaults
            | TypeMapping::BindLegacyTypevars(_)
            | TypeMapping::EagerExpansion
            | TypeMapping::GeneralizeLocalTypes(_)
            | TypeMapping::StubToRuntime(_)
            | TypeMapping::RescopeReturnCallables(_)
            | TypeMapping::ApplyRecursiveSubstitution(_)
            | TypeMapping::AttachRegexGroups(_)
            | TypeMapping::ForgetGeneratorItems
            | TypeMapping::SolveUnspecialized(_)
            | TypeMapping::WidenRecursiveInference(_)
            | TypeMapping::WidenGrowingRanges(_) => Type::TypeVar(self),
            TypeMapping::Materialize(materialization_kind) => {
                if visitor.materialize_typevar_bounds_and_defaults {
                    Type::TypeVar(self.materialize_impl(db, env, *materialization_kind, visitor))
                } else {
                    Type::TypeVar(self)
                }
            }
        }
    }

    /// Returns the static upper bound used when materializing a gradual type argument.
    ///
    /// Constraints are unioned only when materializing an exposed member, where their union is a
    /// valid conservative upper bound. A bound may recursively refer to its own generic class,
    /// either directly or through other bounds. Such a bound has no finite static top
    /// materialization, so recover from its cycle without applying an upper bound.
    pub(super) fn top_materialized_upper_bound(self, db: &'db dyn Db) -> Option<Type<'db>> {
        #[salsa::tracked(
            returns(copy),
            cycle_result=|_, _, _| None,
            heap_size=ruff_memory_usage::heap_size
        )]
        fn top_materialized_upper_bound_inner<'db>(
            db: &'db dyn Db,
            bound_typevar: BoundTypeVarInstance<'db>,
        ) -> Option<Type<'db>> {
            let env =
                ProgramEnvironment::from_program(bound_typevar.binding_context(db).program(db));

            // every caller intersects the result into a *specialization*, so a bound naming
            // another type variable has nothing to offer here: substituting it would leave that
            // variable in the specialization
            if bound_typevar.typevar(db).bound_mentions_typevars(db) {
                return None;
            }

            bound_typevar
                .typevar(db)
                .bound_or_constraints(db, &env)
                .map(|bound_or_constraints| {
                    bound_or_constraints
                        .as_type(db, &env)
                        .top_materialization(db, &env)
                })
        }

        top_materialized_upper_bound_inner(db, self)
    }
}

pub(super) fn walk_bound_type_var_type<'db, V: visitor::TypeVisitor<'db> + ?Sized>(
    db: &'db dyn Db,
    bound_typevar: BoundTypeVarInstance<'db>,
    visitor: &V,
) {
    visitor.visit_type_var_type(db, bound_typevar.typevar(db));
}

impl<'db> BoundTypeVarInstance<'db> {
    /// Returns the default value of this typevar, recursively applying its binding context to any
    /// other typevars that appear in the default.
    ///
    /// For instance, in
    ///
    /// ```py
    /// T = TypeVar("T")
    /// U = TypeVar("U", default=T)
    ///
    /// # revealed: typing.TypeVar[U = typing.TypeVar[T]]
    /// reveal_type(U)
    ///
    /// # revealed: typing.Generic[T, U = T@C]
    /// class C(reveal_type(Generic[T, U])): ...
    /// ```
    ///
    /// In the first case, the use of `U` is unbound, and so we have a `TypeVarInstance`, and its
    /// default value (`T`) is also unbound.
    ///
    /// By using `U` in the generic class, it becomes bound, and so we have a
    /// `BoundTypeVarInstance`. As part of binding `U` we must also bind its default value
    /// (resulting in `T@C`).
    pub fn default_type(self, db: &'db dyn Db) -> Option<Type<'db>> {
        bound_typevar_default_type(db, self)
    }

    fn materialize_impl(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        materialization_kind: MaterializationKind,
        visitor: &ApplyTypeMappingVisitor<'_, 'db>,
    ) -> Self {
        self.with_typevar(
            db,
            self.typevar(db)
                .materialize_impl(db, env, materialization_kind, visitor),
        )
    }

    /// Whether any end of this type variable's bound, or any of its constraints, mentions `Self`.
    ///
    /// A lazily-evaluated bound is invisible to [`Type::contains_self`], so callers that need to
    /// know whether `Self` binding has any work to do must ask this separately. That covers the
    /// lower end of a basedpython bound range (`def method[T: Self..object]`), which is lazy too
    pub(crate) fn bounds_mention_self(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> bool {
        let typevar = self.typevar(db);
        if typevar
            .lower_bound(db)
            .is_some_and(|lower_bound| lower_bound.contains_self(db, env))
        {
            return true;
        }
        match typevar.bound_or_constraints(db, env) {
            None => false,
            Some(TypeVarBoundOrConstraints::UpperBound(bound)) => bound.contains_self(db, env),
            Some(TypeVarBoundOrConstraints::Constraints(constraints)) => constraints
                .elements(db)
                .iter()
                .any(|constraint| constraint.contains_self(db, env)),
        }
    }

    /// Rewrite this type variable's bound, constraints, and default through `type_mapping`,
    /// and give the result `identity`.
    fn with_mapped_bound_and_default(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        identity: BoundTypeVarIdentity<'db>,
        type_mapping: &TypeMapping<'_, 'db>,
        visitor: &ApplyTypeMappingVisitor<'_, 'db>,
    ) -> Self {
        let typevar = self.typevar(db);
        let bound_or_constraints = typevar.bound_or_constraints(db, env);
        let lower_bound = typevar.lower_bound(db);
        let default = self.default_type(db);

        let mapped_bound_or_constraints = bound_or_constraints.map(|bound_or_constraints| {
            bound_or_constraints.apply_type_mapping_impl(db, env, type_mapping, visitor)
        });
        let mapped_lower_bound = lower_bound.map(|ty| {
            ty.apply_type_mapping_impl(db, env, type_mapping, TypeContext::default(), visitor)
        });
        let mapped_default = default.map(|ty| {
            ty.apply_type_mapping_impl(db, env, type_mapping, TypeContext::default(), visitor)
        });
        // Replacing unchanged lazy bounds or defaults with eager values changes the interned
        // typevar even when freshening only needs a new occurrence identity.
        let typevar = if mapped_bound_or_constraints == bound_or_constraints
            && mapped_lower_bound == lower_bound
            && mapped_default == default
        {
            typevar
        } else {
            TypeVarInstance::new(
                db,
                typevar.identity(db),
                mapped_bound_or_constraints.map(Into::into),
                mapped_lower_bound.map(Into::into),
                typevar.explicit_variance(db),
                mapped_default.map(Into::into),
            )
        };

        Self::new_internal(db, typevar, identity)
    }

    pub(super) fn to_instance(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<InstanceProjection<Self>> {
        Some(
            self.typevar(db)
                .to_instance(db, env)?
                .map(|typevar| self.with_typevar(db, typevar)),
        )
    }
}

/// The kind of element that can be assigned to a typevar.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, get_size2::GetSize)]
pub(crate) enum TypeVarDomain {
    /// "Plain" typevars and `ParamSpec` components (e.g. `P.args` and `P.kwargs`) are mapped to
    /// types
    Type,
    /// `ParamSpec`s are mapped to parameter signatures
    ParameterSignature,
    /// `TypeVarTuple`s are mapped to type tuples
    TypeTuple,
}

impl TypeVarDomain {
    pub(crate) fn bottom(self, db: &dyn Db) -> Type<'_> {
        match self {
            TypeVarDomain::Type => Type::Never,
            TypeVarDomain::ParameterSignature => {
                Type::paramspec_value_callable(db, Parameters::bottom())
            }
            // TODO: Choose the correct top type once we support TypeVarTuple in constraint sets
            TypeVarDomain::TypeTuple => Type::Never,
        }
    }

    pub(crate) fn top(self, db: &dyn Db) -> Type<'_> {
        match self {
            TypeVarDomain::Type => Type::object(),
            TypeVarDomain::ParameterSignature => {
                Type::paramspec_value_callable(db, Parameters::top())
            }
            // TODO: Choose the correct top type once we support TypeVarTuple in constraint sets
            TypeVarDomain::TypeTuple => Type::object(),
        }
    }
}

/// The origin of an implicit `Self` type variable.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub enum SelfTypeVarOrigin<'db> {
    /// The class that owns this `Self` type variable.
    Class(ClassLiteral<'db>),
    /// A receiver whose type is not yet known, such as when preparing a protocol interface.
    ReceiverPlaceholder,
    /// A synthesized `TypedDict` schema with no defining class.
    SynthesizedTypedDict,
}

/// Whether this typevar was created via the legacy `TypeVar` constructor, using PEP 695 syntax,
/// or an implicit typevar like `Self` was used.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub enum TypeVarKind<'db> {
    /// `T = TypeVar("T")`
    LegacyTypeVar,
    /// `def foo[T](x: T) -> T: ...`
    Pep695TypeVar,
    /// `typing.Self` or a synthetic `Self` type variable.
    TypingSelf { origin: SelfTypeVarOrigin<'db> },
    /// `P = ParamSpec("P")`
    LegacyParamSpec,
    /// `def foo[**P]() -> None: ...`
    Pep695ParamSpec,
    /// `Ts = TypeVarTuple("Ts")`
    LegacyTypeVarTuple,
    /// `def foo[*Ts]() -> None: ...`
    Pep695TypeVarTuple,
    /// basedpython `class A[**Kwargs]: ...`
    ///
    /// in a basedpython file `**Name` is a *keyword-variadic pack* — an ordered
    /// mapping of parameter name to type — not a `ParamSpec`. it shares the
    /// `ParamSpec` value representation (a callable-shaped value) but is
    /// specialized by keyword (`A[foo=int, bar=str]`) and has no
    /// `.args`/`.kwargs` components
    Pep695KeywordVariadic,
    /// `Alias: typing.TypeAlias = T`
    Pep613Alias,
    /// basedpython: the anonymous type parameter an unannotated `def f(x)` parameter opens
    /// under `sound-types`.
    ///
    /// It is a `some` hole that nobody wrote: named after the parameter, bound by whatever the
    /// function turns out to require of it, and defaulted to the parameter's default value.
    InferredParameter,
    /// basedpython: an argument that `_` leaves out, as in `dict[str, _]`.
    ///
    /// What completes the type gives the argument: the value a declaration binds, or the call the
    /// type is used in. It is identified by where the `_` is written, so that two of them in one
    /// type are solved apart.
    Hole { file: File, node: NodeIndex },
}

impl TypeVarKind<'_> {
    /// The kind declared by a PEP-695 `**Name` type parameter.
    ///
    /// basedpython spells its keyword-variadic packs with the same `**Name` syntax python uses
    /// for `ParamSpec`, so the declaring file decides which one it is.
    ///
    /// Stubs are excluded: `.byi` is the interop surface with python's typing ecosystem, and the
    /// vendored typeshed is machine-converted from upstream, where `**P` means `ParamSpec`. A
    /// `ParamSpec` generic can still be declared in `.by` with the legacy `P = ParamSpec("P")`
    /// form.
    pub(super) const fn double_starred_type_param(source_type: PySourceType) -> Self {
        match source_type {
            PySourceType::BasedPython => Self::Pep695KeywordVariadic,
            _ => Self::Pep695ParamSpec,
        }
    }

    /// basedpython: a keyword-variadic pack is declared with PEP 695 syntax, and the type
    /// parameter an unannotated parameter opens belongs to its function the way a PEP 695
    /// function type parameter does, so both are scoped lexically
    pub(super) const fn is_pep695(self) -> bool {
        match self {
            Self::Pep695TypeVar
            | Self::Pep695ParamSpec
            | Self::Pep695TypeVarTuple
            | Self::Pep695KeywordVariadic
            | Self::InferredParameter => true,
            Self::LegacyTypeVar
            | Self::TypingSelf { .. }
            | Self::LegacyParamSpec
            | Self::LegacyTypeVarTuple
            | Self::Pep613Alias
            | Self::Hole { .. } => false,
        }
    }

    const fn is_paramspec(self) -> bool {
        matches!(self, Self::LegacyParamSpec | Self::Pep695ParamSpec)
    }

    pub(crate) const fn is_keyword_variadic(self) -> bool {
        matches!(self, Self::Pep695KeywordVariadic)
    }

    /// Whether this typevar is specialized by a *parameter list* rather than by a type, and so
    /// carries the callable-shaped value representation built by
    /// [`Type::paramspec_value_callable`](crate::types::Type::paramspec_value_callable).
    ///
    /// [`ParamSpec`](Self::is_paramspec) and basedpython's
    /// [keyword-variadic packs](Self::is_keyword_variadic) differ in how that parameter list is
    /// spelled and used, but agree on how it is stored.
    pub(super) const fn is_parameter_pack(self) -> bool {
        self.is_paramspec() || self.is_keyword_variadic()
    }

    pub(super) const fn is_typevartuple(self) -> bool {
        matches!(self, Self::LegacyTypeVarTuple | Self::Pep695TypeVarTuple)
    }

    const fn is_typing_self(self) -> bool {
        matches!(self, Self::TypingSelf { .. })
    }
}

/// The identity of a type variable.
///
/// This represents the core identity of a typevar, independent of its bounds or constraints. Two
/// typevars have the same identity if they represent the same logical typevar, even if their
/// bounds have been materialized differently.
#[salsa::interned(debug, heap_size=ruff_memory_usage::heap_size)]
pub struct TypeVarIdentity<'db> {
    /// The name of this TypeVar (e.g. `T`)
    #[returns(ref)]
    pub(crate) name: Name,

    /// The type var's definition (None if synthesized)
    #[returns(copy)]
    pub(crate) definition: Option<Definition<'db>>,

    /// The kind of typevar (PEP 695, Legacy, or TypingSelf)
    #[returns(copy)]
    pub(crate) kind: TypeVarKind<'db>,
}

impl get_size2::GetSize for TypeVarIdentity<'_> {}

impl<'db> TypeVarIdentity<'db> {
    fn with_name_suffix(self, db: &'db dyn Db, suffix: &str) -> Self {
        let name = Name::concat(&[self.name(db).as_str(), "'", suffix]);
        Self::new(db, name, self.definition(db), self.kind(db))
    }
}

#[expect(clippy::ref_option)]
fn lazy_lower_bound_cycle_recover<'db>(
    db: &'db dyn Db,
    cycle: &salsa::Cycle,
    previous: &Option<Type<'db>>,
    current: Option<Type<'db>>,
    typevar: TypeVarInstance<'db>,
) -> Option<Type<'db>> {
    // Normalize the bound to ensure cycle convergence.
    match (previous, current) {
        (Some(prev), Some(current)) => {
            let env = &ProgramEnvironment::from_definition(typevar.definition(db)?);
            Some(current.cycle_normalized(db, env, *prev, cycle))
        }
        (None, Some(current)) => {
            let env = &ProgramEnvironment::from_definition(typevar.definition(db)?);
            Some(current.recursive_type_normalized(db, env, cycle))
        }
        (_, None) => None,
    }
}

#[expect(clippy::ref_option)]
fn lazy_bound_cycle_recover<'db>(
    db: &'db dyn Db,
    cycle: &salsa::Cycle,
    previous: &Option<Type<'db>>,
    current: Option<Type<'db>>,
    typevar: TypeVarInstance<'db>,
) -> Option<Type<'db>> {
    // Normalize the bounds/constraints to ensure cycle convergence.
    let current = current?;
    let program_file = typevar
        .definition(db)
        .expect("a lazy TypeVar bound must have a source definition")
        .program_file(db);
    let env = ProgramEnvironment::from_file(program_file);
    Some(match previous {
        Some(prev) => current.cycle_normalized(db, &env, *prev, cycle),
        None => current.recursive_type_normalized(db, &env, cycle),
    })
}

#[allow(clippy::trivially_copy_pass_by_ref)]
#[expect(clippy::ref_option)]
fn lazy_constraints_cycle_recover<'db>(
    db: &'db dyn Db,
    cycle: &salsa::Cycle,
    previous: &Option<TypeVarConstraints<'db>>,
    current: Option<TypeVarConstraints<'db>>,
    typevar: TypeVarInstance<'db>,
) -> Option<TypeVarConstraints<'db>> {
    // Normalize the bounds/constraints to ensure cycle convergence.
    let current = current?;
    let program_file = typevar
        .definition(db)
        .expect("lazy TypeVar constraints must have a source definition")
        .program_file(db);
    let env = ProgramEnvironment::from_file(program_file);
    Some(match previous {
        Some(prev) => current.cycle_normalized(db, &env, *prev, cycle),
        None => current.recursive_type_normalized(db, &env, cycle),
    })
}

#[expect(clippy::ref_option)]
fn lazy_default_cycle_recover<'db>(
    db: &'db dyn Db,
    cycle: &salsa::Cycle,
    previous_default: &Option<Type<'db>>,
    current: Option<Type<'db>>,
    typevar: TypeVarInstance<'db>,
) -> Option<Type<'db>> {
    // Normalize the default to ensure cycle convergence.
    let current = current?;
    let program_file = typevar
        .definition(db)
        .expect("a lazy TypeVar default must have a source definition")
        .program_file(db);
    let env = ProgramEnvironment::from_file(program_file);
    Some(match previous_default {
        Some(prev) => current.cycle_normalized(db, &env, *prev, cycle),
        None => current.recursive_type_normalized(db, &env, cycle),
    })
}

/// Where a type variable is bound and usable.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub enum BindingContext<'db> {
    /// The definition of the generic class, function, or type alias that binds this typevar.
    Definition(Definition<'db>),
    /// The typevar is synthesized internally, and is not associated with a particular definition
    /// in the source, but is still bound and eligible for specialization inference. Its program
    /// identifies the environment that cannot otherwise be recovered from a source definition.
    Synthetic(Program<'db>),
}

impl<'db> From<Definition<'db>> for BindingContext<'db> {
    fn from(definition: Definition<'db>) -> Self {
        BindingContext::Definition(definition)
    }
}

impl<'db> BindingContext<'db> {
    pub(crate) fn definition(self) -> Option<Definition<'db>> {
        match self {
            BindingContext::Definition(definition) => Some(definition),
            BindingContext::Synthetic(_) => None,
        }
    }

    fn program(self, db: &'db dyn Db) -> Program<'db> {
        match self {
            Self::Definition(definition) => definition.program(db),
            Self::Synthetic(program) => program,
        }
    }

    pub(super) fn name(self, db: &'db dyn Db) -> Option<String> {
        self.definition().and_then(|definition| definition.name(db))
    }
}

#[derive(Copy, Clone, Debug, Hash, PartialEq, Eq, get_size2::GetSize)]
pub(crate) enum ParamSpecAttrKind {
    Args,
    Kwargs,
}

impl ParamSpecAttrKind {
    /// Returns the component represented by a `ParamSpec` attribute name.
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        match name {
            "args" => Some(Self::Args),
            "kwargs" => Some(Self::Kwargs),
            _ => None,
        }
    }
}

impl std::fmt::Display for ParamSpecAttrKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ParamSpecAttrKind::Args => f.write_str("args"),
            ParamSpecAttrKind::Kwargs => f.write_str("kwargs"),
        }
    }
}

/// The identity of a bound type variable occurrence.
///
/// The binding context distinguishes occurrences such as `T@ClassC` and `T@FunctionF`.
/// Within a context, the nonce distinguishes fresh occurrences of a callable's binders.
/// A captured binder also records the receiving `ParamSpec`, so deriving the same capture
/// again reproduces the same identity. Materializing its bounds or constraints preserves
/// that identity.
#[derive(Debug, Clone, Copy, Eq, Hash, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub struct BoundTypeVarIdentity<'db> {
    pub(crate) identity: TypeVarIdentity<'db>,
    origin: BindingOrigin<'db>,
    /// If [`Some`], this indicates that this type variable is the `args` or `kwargs` component
    /// of a `ParamSpec` i.e., `P.args` or `P.kwargs`.
    pub(super) paramspec_attr: Option<ParamSpecAttrKind>,
    freshness: TypeVarNonce,
}

impl<'db> BoundTypeVarIdentity<'db> {
    pub(super) fn binding_context(self, db: &'db dyn Db) -> BindingContext<'db> {
        match self.origin {
            BindingOrigin::Original(context) => context,
            BindingOrigin::Captured(capture) => capture.context(db),
        }
    }

    pub(super) fn shares_binding(self, other: Self) -> bool {
        self.origin == other.origin && self.freshness == other.freshness
    }

    fn freshen(&mut self, db: &'db dyn Db, freshening: TypeVarFreshening<'db>) {
        match freshening {
            TypeVarFreshening::Offset(delta) => self.freshness = self.freshness.add(delta),
            TypeVarFreshening::Capture(paramspec) => {
                self.origin = BindingOrigin::Captured(CapturedBinding::new(
                    db,
                    self.binding_context(db),
                    paramspec.binder(),
                ));
            }
        }
    }

    fn binder_without_offset(mut self) -> Self {
        self.freshness = TypeVarNonce::NONE;
        self.binder()
    }

    fn kind(self, db: &'db dyn Db) -> TypeVarKind<'db> {
        self.identity.kind(db)
    }

    /// The identity of the binder, shared by a `ParamSpec` and its `args` and `kwargs`.
    /// Fresh occurrences of the same declaration keep distinct binder identities.
    pub(super) fn binder(mut self) -> Self {
        self.paramspec_attr = None;
        self
    }
}

impl<'db> Type<'db> {
    /// Returns the free type variables in this type and whether any lazy attributes were skipped.
    pub(super) fn free_typevars(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> (TypeVarSet<'db>, bool) {
        #[salsa::tracked(returns(copy), cycle_initial=|_, _, _, _, _| (TypeVarSet::None, false), heap_size=ruff_memory_usage::heap_size)]
        fn non_atomic_free_typevars<'db>(
            db: &'db dyn Db,
            program: Program<'db>,
            ty: NonAtomicType<'db>,
        ) -> (TypeVarSet<'db>, bool) {
            struct CollectFreeTypeVars<'a, 'db> {
                env: &'a ProgramEnvironment<'db>,
                variables: RefCell<FxIndexSet<BoundTypeVarInstance<'db>>>,
                skipped_lazy: Cell<bool>,
            }

            impl<'db> TypeVisitor<'db> for CollectFreeTypeVars<'_, 'db> {
                fn program_environment(&self) -> &ProgramEnvironment<'db> {
                    self.env
                }

                fn should_visit_lazy_type_attributes(&self) -> bool {
                    false
                }

                fn notify_skipped_lazy_type_attributes(&self) {
                    self.skipped_lazy.set(true);
                }

                fn visit_type_var_type(&self, _db: &'db dyn Db, _typevar: TypeVarInstance<'db>) {
                    // Immediately return, since we don't need to recurse into the typevar's bounds,
                    // constraints, or default. Those might contain other typevars, but those other
                    // typevars are not free variables of this occurrence, and don't need to be added
                    // to the final result.
                }

                fn visit_signature(&self, db: &'db dyn Db, signature: &Signature<'db>) {
                    // Each overload binds its own type variables. A captured type variable is still
                    // free in the callable.
                    let Some(context) = signature.generic_context else {
                        return walk_signature(db, signature, self);
                    };
                    let enclosing = self.variables.take();
                    walk_signature(db, signature, self);
                    let candidates = self.variables.replace(enclosing);
                    self.variables.borrow_mut().extend(
                        candidates
                            .into_iter()
                            .filter(|variable| !context.contains(db, variable.identity(db))),
                    );
                }

                fn visit_generic_alias_type(&self, db: &'db dyn Db, alias: GenericAlias<'db>) {
                    for ty in alias.specialization(db).types(db) {
                        self.visit_type(db, *ty);
                    }
                }

                fn visit_type_alias_type(&self, db: &'db dyn Db, alias: TypeAliasType<'db>) {
                    self.notify_skipped_lazy_type_attributes();
                    let Some(specialization) = alias.specialization(db) else {
                        return;
                    };
                    let parameters = specialization.generic_context(db).variables(db);
                    let origin = alias.unspecialized(db);
                    for (parameter, &argument) in parameters.zip(specialization.types(db)) {
                        // With `type Constant[T] = int`, the value of T has no effect on the alias.
                        let variance = origin.variance_of(db, self.env, parameter.identity(db));
                        if variance.evaluate(db) != TypeVarVariance::Bivariant {
                            self.visit_type(db, argument);
                        }
                    }
                }

                fn visit_type(&self, db: &'db dyn Db, ty: Type<'db>) {
                    let (typevars, skipped_lazy) = ty.free_typevars(db, self.env);
                    self.variables.borrow_mut().extend(typevars.iter(db));
                    if skipped_lazy {
                        self.notify_skipped_lazy_type_attributes();
                    }
                }
            }

            let collector = CollectFreeTypeVars {
                env: &ProgramEnvironment::from_program(program),
                variables: RefCell::default(),
                skipped_lazy: Cell::new(false),
            };
            walk_non_atomic_type(db, ty, &collector);
            (
                TypeVarSet::from_typevars(db, collector.variables.into_inner()),
                collector.skipped_lazy.get(),
            )
        }

        match TypeKind::from(self) {
            TypeKind::Atomic => (TypeVarSet::None, false),
            TypeKind::NonAtomic(NonAtomicType::TypeVar(variable)) => {
                // Walking `Callable[P, R]` visits P.args and P.kwargs separately. Both
                // projections also depend on P itself.
                let unprojected = variable
                    .paramspec_attr(db)
                    .map(|_| variable.without_paramspec_attr(db));
                (
                    TypeVarSet::from_typevars(db, std::iter::once(variable).chain(unprojected)),
                    false,
                )
            }
            TypeKind::NonAtomic(ty) => non_atomic_free_typevars(db, env.program(db), ty),
        }
    }
}

/// A set of bound typevar occurrences.
///
/// Membership is keyed by [`BoundTypeVarIdentity`], including any freshness nonce, while the first
/// bound instance encountered for each identity is retained. This lets a fresh generic-callable
/// occurrence be inferable without making the surrounding source-level typevar inferable.
#[derive(Clone, Copy, Debug, Hash, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) enum TypeVarSet<'db> {
    None,
    Some(TypeVarSetInner<'db>),
    /// Every bound typevar occurrence can acquire bounds in this relation.
    All,
}

impl<'db> TypeVarSet<'db> {
    /// Collects the binders of all the signatures in order. Interning each successive
    /// prefix would retain a quadratic number of entries for generic overloads.
    pub(super) fn from_contexts(db: &'db dyn Db, contexts: &[GenericContext<'db>]) -> Self {
        match contexts {
            [] => Self::None,
            [context] => context.inferable_typevars(db),
            _ => Self::from_typevars(
                db,
                contexts.iter().flat_map(|context| context.variables(db)),
            ),
        }
    }

    pub(crate) fn from_typevars(
        db: &'db dyn Db,
        typevars: impl IntoIterator<Item = BoundTypeVarInstance<'db>>,
    ) -> Self {
        let mut typevars = typevars.into_iter().peekable();
        if typevars.peek().is_none() {
            return TypeVarSet::None;
        }

        let mut set = FxOrderMap::default();
        for typevar in typevars {
            set.entry(typevar.identity(db)).or_insert(typevar);
        }
        set.shrink_to_fit();
        Self::Some(TypeVarSetInner::new_internal(db, set))
    }
}

#[salsa::interned(debug, constructor=new_internal, heap_size=ruff_memory_usage::heap_size)]
pub(crate) struct TypeVarSetInner<'db> {
    #[returns(ref)]
    typevars: FxOrderMap<BoundTypeVarIdentity<'db>, BoundTypeVarInstance<'db>>,
}

// The Salsa heap is tracked separately.
impl get_size2::GetSize for TypeVarSetInner<'_> {}

impl<'db> BoundTypeVarIdentity<'db> {
    pub(crate) fn is_inferable(self, db: &'db dyn Db, inferable: TypeVarSet<'db>) -> bool {
        match inferable {
            TypeVarSet::None => false,
            TypeVarSet::All => true,
            TypeVarSet::Some(inner) => inner.typevars(db).contains_key(&self),
        }
    }
}

impl<'db> BoundTypeVarInstance<'db> {
    pub(crate) fn is_inferable(self, db: &'db dyn Db, inferable: TypeVarSet<'db>) -> bool {
        inferable == TypeVarSet::All || self.identity(db).is_inferable(db, inferable)
    }
}

impl<'db> TypeVarSet<'db> {
    pub(crate) fn merge(self, db: &'db dyn Db, other: Self) -> Self {
        #[salsa::tracked(returns(copy), heap_size=ruff_memory_usage::heap_size)]
        fn merge_inner<'db>(
            db: &'db dyn Db,
            self_inner: TypeVarSetInner<'db>,
            other_inner: TypeVarSetInner<'db>,
        ) -> TypeVarSet<'db> {
            TypeVarSet::from_typevars(
                db,
                self_inner
                    .typevars(db)
                    .values()
                    .chain(other_inner.typevars(db).values())
                    .copied(),
            )
        }

        match (self, other) {
            (TypeVarSet::All, _) | (_, TypeVarSet::All) => TypeVarSet::All,
            (TypeVarSet::None, other) | (other, TypeVarSet::None) => other,
            (TypeVarSet::Some(self_inner), TypeVarSet::Some(other_inner)) => {
                merge_inner(db, self_inner, other_inner)
            }
        }
    }

    /// Returns the variables explicitly selected for inference. An unrestricted relation
    /// can collect bounds on any variable without explicitly selecting any.
    pub(super) fn explicit_typevars(self) -> Self {
        match self {
            Self::All => Self::None,
            typevars => typevars,
        }
    }

    /// Iterates a finite set of type variables. Callers must resolve `All` against a finite
    /// set of variables before enumerating it.
    pub(crate) fn iter(
        self,
        db: &'db dyn Db,
    ) -> impl Iterator<Item = BoundTypeVarInstance<'db>> + 'db {
        match self {
            TypeVarSet::All => panic!("cannot enumerate an unrestricted set of type variables"),
            TypeVarSet::None => Either::Left(std::iter::empty()),
            TypeVarSet::Some(inner) => Either::Right(inner.typevars(db).values().copied()),
        }
    }

    // Keep this around for debugging purposes
    #[cfg_attr(not(test), expect(dead_code))]
    fn display(self, db: &'db dyn Db) -> String {
        if self == Self::All {
            return "All".to_string();
        }
        format!(
            "[{}]",
            self.iter(db)
                .map(|typevar| typevar.identity(db).display(db))
                .format(", ")
        )
    }
}

#[salsa::tracked(
    returns(copy),
    cycle_initial=|_, id, _, _| Some(Type::divergent(id)),
    cycle_fn=bound_typevar_default_type_cycle_recover,
    heap_size=ruff_memory_usage::heap_size
)]
fn bound_typevar_default_type<'db>(
    db: &'db dyn Db,
    bound_typevar: BoundTypeVarInstance<'db>,
) -> Option<Type<'db>> {
    let typevar = bound_typevar.typevar(db);
    typevar._default(db)?;
    let definition = typevar
        .definition(db)
        .expect("a bound TypeVar with a default must have a source definition");
    let env = ProgramEnvironment::from_definition(definition);
    let default = typevar.default_type(db, &env)?;
    let binding_context = bound_typevar.binding_context(db);

    Some(default.apply_type_mapping(
        db,
        &env,
        &TypeMapping::BindLegacyTypevars(binding_context),
        TypeContext::default(),
    ))
}

#[expect(clippy::ref_option)]
fn bound_typevar_default_type_cycle_recover<'db>(
    db: &'db dyn Db,
    cycle: &salsa::Cycle,
    previous_default: &Option<Type<'db>>,
    default: Option<Type<'db>>,
    bound_typevar: BoundTypeVarInstance<'db>,
) -> Option<Type<'db>> {
    let default = default?;
    let program_file = bound_typevar
        .typevar(db)
        .definition(db)
        .expect("a bound TypeVar with a default must have a source definition")
        .program_file(db);
    let env = ProgramEnvironment::from_file(program_file);
    Some(match previous_default {
        Some(previous) => default.cycle_normalized(db, &env, *previous, cycle),
        None => default.recursive_type_normalized(db, &env, cycle),
    })
}

/// Whether a typevar's basedpython lower bound is eagerly specified or lazily evaluated.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
pub enum TypeVarLowerBoundEvaluation<'db> {
    /// The lower bound is lazily evaluated.
    Lazy,
    /// The lower bound is eagerly specified.
    Eager(Type<'db>),
}

impl<'db> From<Type<'db>> for TypeVarLowerBoundEvaluation<'db> {
    fn from(value: Type<'db>) -> Self {
        TypeVarLowerBoundEvaluation::Eager(value)
    }
}

/// Whether a typevar default is eagerly specified or lazily evaluated.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
pub enum TypeVarDefaultEvaluation<'db> {
    /// The default type is lazily evaluated.
    Lazy,
    /// The default type is eagerly specified.
    Eager(Type<'db>),
}

impl<'db> From<Type<'db>> for TypeVarDefaultEvaluation<'db> {
    fn from(value: Type<'db>) -> Self {
        TypeVarDefaultEvaluation::Eager(value)
    }
}

/// Whether a typevar bound/constraints is eagerly specified or lazily evaluated.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
pub enum TypeVarBoundOrConstraintsEvaluation<'db> {
    /// There is a lazily-evaluated upper bound.
    LazyUpperBound,
    /// There is a lazily-evaluated set of constraints.
    LazyConstraints,
    /// The upper bound/constraints are eagerly specified.
    Eager(TypeVarBoundOrConstraints<'db>),
    /// basedpython: the bound of the `kwargs` of a keyword-variadic pack, which is a mapping. The
    /// pack's own bound describes its fields instead, and is reached through
    /// [`TypeVarInstance::pack_bound`]. It is kept beside this one, for the pack to have again
    /// when it is taken from its `kwargs`.
    PackComponent(
        TypeVarBoundOrConstraints<'db>,
        Option<DeclaredPackBound<'db>>,
    ),
}

/// basedpython: the bound a keyword-variadic pack is declared with, `int` in `**K: int`.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
pub enum DeclaredPackBound<'db> {
    /// The bound is inferred from the declaration when it is needed.
    Lazy,
    Eager(Type<'db>),
}

impl<'db> From<TypeVarBoundOrConstraints<'db>> for TypeVarBoundOrConstraintsEvaluation<'db> {
    fn from(value: TypeVarBoundOrConstraints<'db>) -> Self {
        TypeVarBoundOrConstraintsEvaluation::Eager(value)
    }
}

/// Type variable constraints (e.g. `T: (int, str)`).
/// This is structurally identical to [`UnionType`], except that it does not perform simplification and preserves the element types.
#[salsa::interned(debug, heap_size=ruff_memory_usage::heap_size)]
pub struct TypeVarConstraints<'db> {
    #[returns(ref)]
    pub(super) elements: Box<[Type<'db>]>,
}

impl get_size2::GetSize for TypeVarConstraints<'_> {}

fn walk_type_var_constraints<'db, V: visitor::TypeVisitor<'db> + ?Sized>(
    db: &'db dyn Db,
    constraints: TypeVarConstraints<'db>,
    visitor: &V,
) {
    for ty in constraints.elements(db) {
        visitor.visit_type(db, *ty);
    }
}

impl<'db> TypeVarConstraints<'db> {
    pub(super) fn as_type(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Type<'db> {
        UnionType::from_elements(db, env, self.elements(db))
    }

    /// Whether every constraint in `self` has an equivalent constraint in `other`.
    ///
    /// For example, `(int, str)` is a subset of `(int, str, bytes)`, but `(bool, str)` is not
    /// a subset of `(int, str)`: `bool` is a subtype of `int`, but is not equivalent to it.
    pub(super) fn is_subset_of(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        other: Self,
    ) -> bool {
        self.elements(db).iter().all(|constraint| {
            other.elements(db).iter().any(|other_constraint| {
                // Union types preserve element order, so `int | str` and `str | int` can
                // compare unequal with `==` even though they are equivalent constraints.
                constraint.is_equivalent_to(db, env, *other_constraint)
            })
        })
    }

    fn to_instance(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<InstanceProjection<TypeVarConstraints<'db>>> {
        let mut instance_elements = Vec::new();
        let mut is_exact = true;
        for ty in self.elements(db) {
            let projection = ty.to_instance(db, env)?;
            is_exact &= projection.is_exact();
            instance_elements.push(projection.into_inner());
        }
        Some(InstanceProjection::new(
            TypeVarConstraints::new(db, instance_elements.into_boxed_slice()),
            is_exact,
        ))
    }

    pub(super) fn map(
        self,
        db: &'db dyn Db,
        transform_fn: impl FnMut(&Type<'db>) -> Type<'db>,
    ) -> Self {
        let mapped = self
            .elements(db)
            .iter()
            .map(transform_fn)
            .collect::<Box<_>>();
        TypeVarConstraints::new(db, mapped)
    }

    pub(crate) fn map_with_boundness_and_qualifiers(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        mut transform_fn: impl FnMut(&Type<'db>) -> PlaceAndQualifiers<'db>,
    ) -> PlaceAndQualifiers<'db> {
        let mut builder = UnionBuilder::new(db, env);
        let mut qualifiers = TypeQualifiers::empty();

        let mut all_unbound = true;
        let mut possibly_unbound = false;
        let mut origin = TypeOrigin::Declared;
        for ty in self.elements(db) {
            let PlaceAndQualifiers {
                place: ty_member,
                qualifiers: new_qualifiers,
            } = transform_fn(ty);
            qualifiers |= new_qualifiers;
            match ty_member {
                Place::Undefined => {
                    possibly_unbound = true;
                }
                Place::Defined(DefinedPlace {
                    ty: ty_member,
                    origin: member_origin,
                    definedness: member_boundness,
                    ..
                }) => {
                    origin = origin.merge(member_origin);
                    if member_boundness == Definedness::PossiblyUndefined {
                        possibly_unbound = true;
                    }

                    all_unbound = false;
                    builder = builder.add(ty_member);
                }
            }
        }
        PlaceAndQualifiers {
            place: if all_unbound {
                Place::Undefined
            } else {
                Place::Defined(DefinedPlace {
                    ty: builder.build(),
                    origin,
                    definedness: if possibly_unbound {
                        Definedness::PossiblyUndefined
                    } else {
                        Definedness::AlwaysDefined
                    },
                    public_type_policy: PublicTypePolicy::Raw,
                    provenance: Provenance::Unknown,
                })
            },
            qualifiers,
        }
    }

    fn materialize_impl(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        materialization_kind: MaterializationKind,
        visitor: &ApplyTypeMappingVisitor<'_, 'db>,
    ) -> Self {
        let materialized = self
            .elements(db)
            .iter()
            .map(|ty| ty.materialize(db, env, materialization_kind, visitor))
            .collect::<Box<_>>();
        TypeVarConstraints::new(db, materialized)
    }

    fn apply_type_mapping_impl(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        type_mapping: &TypeMapping<'_, 'db>,
        visitor: &ApplyTypeMappingVisitor<'_, 'db>,
    ) -> Self {
        let mapped = self
            .elements(db)
            .iter()
            .map(|ty| {
                ty.apply_type_mapping_impl(db, env, type_mapping, TypeContext::default(), visitor)
            })
            .collect::<Box<_>>();
        TypeVarConstraints::new(db, mapped)
    }

    /// Normalize for cycle recovery by combining with the previous value and
    /// removing divergent types introduced by the cycle.
    ///
    /// See [`Type::cycle_normalized`] for more details on how this works.
    fn cycle_normalized(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        previous: Self,
        cycle: &salsa::Cycle,
    ) -> Self {
        let current_elements = self.elements(db);
        let prev_elements = previous.elements(db);
        TypeVarConstraints::new(
            db,
            current_elements
                .iter()
                .zip(prev_elements.iter())
                .map(|(ty, prev_ty)| ty.cycle_normalized(db, env, *prev_ty, cycle))
                .collect::<Box<_>>(),
        )
    }

    /// Normalize recursive types for cycle recovery when there's no previous value.
    ///
    /// See [`Type::recursive_type_normalized`] for more details.
    fn recursive_type_normalized(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        cycle: &salsa::Cycle,
    ) -> Self {
        self.map(db, |ty| ty.recursive_type_normalized(db, env, cycle))
    }
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
pub enum TypeVarBoundOrConstraints<'db> {
    UpperBound(Type<'db>),
    Constraints(TypeVarConstraints<'db>),
}

pub(super) fn walk_type_var_bounds<'db, V: visitor::TypeVisitor<'db> + ?Sized>(
    db: &'db dyn Db,
    bounds: TypeVarBoundOrConstraints<'db>,
    visitor: &V,
) {
    match bounds {
        TypeVarBoundOrConstraints::UpperBound(bound) => {
            visitor.visit_type(db, bound);
        }
        TypeVarBoundOrConstraints::Constraints(constraints) => {
            walk_type_var_constraints(db, constraints, visitor);
        }
    }
}

impl<'db> TypeVarBoundOrConstraints<'db> {
    fn materialize_impl(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        materialization_kind: MaterializationKind,
        visitor: &ApplyTypeMappingVisitor<'_, 'db>,
    ) -> Self {
        match self {
            TypeVarBoundOrConstraints::UpperBound(bound) => TypeVarBoundOrConstraints::UpperBound(
                bound.materialize(db, env, materialization_kind, visitor),
            ),
            TypeVarBoundOrConstraints::Constraints(constraints) => {
                TypeVarBoundOrConstraints::Constraints(constraints.materialize_impl(
                    db,
                    env,
                    materialization_kind,
                    visitor,
                ))
            }
        }
    }

    pub(crate) fn apply_type_mapping_impl(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        type_mapping: &TypeMapping<'_, 'db>,
        visitor: &ApplyTypeMappingVisitor<'_, 'db>,
    ) -> Self {
        match self {
            TypeVarBoundOrConstraints::UpperBound(bound) => {
                TypeVarBoundOrConstraints::UpperBound(bound.apply_type_mapping_impl(
                    db,
                    env,
                    type_mapping,
                    TypeContext::default(),
                    visitor,
                ))
            }
            TypeVarBoundOrConstraints::Constraints(constraints) => {
                TypeVarBoundOrConstraints::Constraints(constraints.apply_type_mapping_impl(
                    db,
                    env,
                    type_mapping,
                    visitor,
                ))
            }
        }
    }

    /// Represent the bound/constraints of this typevar as a single type, by unioning constraints.
    ///
    /// Careful with this method! It has both semantic and performance gotchas. Unioning
    /// constraints provides a conservative upper bound, but it loses precision. And for many use
    /// cases, it's more efficient to just map over the constraint types directly, rather than
    /// building a union out of them and mapping over that.
    pub(crate) fn as_type(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Type<'db> {
        match self {
            TypeVarBoundOrConstraints::UpperBound(bound) => bound,
            TypeVarBoundOrConstraints::Constraints(constraints) => constraints.as_type(db, env),
        }
    }
}

/// basedpython: how a variadic pack's specialization fails the pack's declared upper bound.
#[derive(Clone, Debug, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) enum PackBoundViolation<'db> {
    /// A member — an element of a `*Ts`, or a field's type in a `**Kwargs` — is outside the
    /// bound. For a whole-pack `*Ts: *(int, str)` the member is the packed tuple itself.
    Member(Type<'db>),
    /// A whole-pack `**Kwargs: **{"a": int}` names a field the specialization does not have.
    MissingField(Name),
}

impl<'db> PackBoundViolation<'db> {
    /// The bound this violation was measured against. Only ever `None` for a pack with no bound,
    /// which cannot produce a violation in the first place.
    fn bound(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        typevar: BoundTypeVarInstance<'db>,
    ) -> Option<Type<'db>> {
        typevar.typevar(db).pack_bound(db, env)
    }

    pub(crate) fn message(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        typevar: BoundTypeVarInstance<'db>,
    ) -> String {
        let bound = Self::bound(db, env, typevar)
            .map(|bound| bound.display(db, env).to_string())
            .unwrap_or_default();
        let kind = if typevar.is_typevartuple(db) {
            "type variable tuple"
        } else {
            "keyword-variadic pack"
        };
        let name = typevar.identity(db).display(db);
        match self {
            Self::Member(member) => format!(
                "Type `{}` is not assignable to upper bound `{bound}` of {kind} `{name}`",
                member.display(db, env),
            ),
            Self::MissingField(field) => {
                format!("Upper bound `{bound}` of {kind} `{name}` requires a field `{field}`")
            }
        }
    }

    /// Attaches the sub-diagnostic explaining *why* the member is not assignable, when there is
    /// a member to explain.
    pub(in crate::types) fn attach_context(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        typevar: BoundTypeVarInstance<'db>,
        diagnostic: &mut LintDiagnosticGuard<'_, '_>,
    ) {
        let (Self::Member(member), Some(bound)) = (self, Self::bound(db, env, typevar)) else {
            return;
        };
        member
            .assignability_error_context(db, env, bound)
            .attach_to(db, env, diagnostic);
    }
}

/// basedpython: checks a variadic pack's specialization against its declared upper bound.
///
/// The star count in the declaration decides which of two readings applies. An unstarred bound
/// bounds every *member* of the pack — every element of a `*Ts: int`, every field of a
/// `**Kwargs: int`. A starred one bounds the pack *as a whole*: `*Ts: *(int, str)` is an ordinary
/// assignability check against the packed tuple, and `**Kwargs: **{"a": int}` requires every
/// field the bound names to be present with an assignable type — extra fields are what an upper
/// bound permits.
///
/// `provided` is the value bound to the pack: a tuple for a `TypeVarTuple`, a parameter-list
/// callable for a keyword-variadic pack.
pub(crate) fn pack_bound_violation<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    typevar: BoundTypeVarInstance<'db>,
    provided: Type<'db>,
    constraints: &ConstraintSetBuilder<'db>,
    inferable: TypeVarSet<'db>,
) -> Option<PackBoundViolation<'db>> {
    let bound = typevar.typevar(db).pack_bound(db, env)?;
    let outside = |member: Type<'db>, bound: Type<'db>| {
        member
            .when_assignable_to(db, env, bound, constraints.unlimited(), inferable)
            .is_never_satisfied(db, env, inferable)
    };

    let whole_pack = typevar.typevar(db).has_whole_pack_bound(db);
    match (whole_pack, typevar.is_typevartuple(db)) {
        (true, true) => outside(provided, bound).then_some(PackBoundViolation::Member(provided)),
        (false, true) => provided
            .exact_tuple_instance_spec(db)
            .and_then(|spec| {
                spec.fixed_elements()
                    .find(|element| outside(**element, bound))
                    .copied()
            })
            .map(PackBoundViolation::Member),
        // an unspecialized, gradual or unknown pack has no fields to check
        (whole_pack, false) => provided.keyword_pack(db).and_then(|pack| {
            let fields = pack.fields;
            if whole_pack {
                // a non-`TypedDict` whole-pack bound is reported where the pack is declared;
                // there is nothing to measure a specialization against here
                let required = bound.as_typed_dict()?.items(db);
                required.iter().find_map(|(name, field)| {
                    match fields.iter().find(|(field_name, _)| *field_name == name) {
                        Some((_, provided_field)) => outside(*provided_field, field.declared_ty)
                            .then(|| PackBoundViolation::Member(*provided_field)),
                        None => Some(PackBoundViolation::MissingField(name.clone())),
                    }
                })
            } else {
                fields
                    .iter()
                    .map(|(_, field)| *field)
                    .chain(pack.rest.map(Parameter::annotated_type))
                    .find(|field| outside(*field, bound))
                    .map(PackBoundViolation::Member)
            }
        }),
    }
}

/// A [`CycleDetector`] that is used in `TypeVarInstance::default_type`.
pub(crate) type TypeVarDefaultVisitor<'db> =
    CycleDetector<'db, VisitTypeVarDefault, TypeVarInstance<'db>, Option<Type<'db>>, 6>;
pub(crate) struct VisitTypeVarDefault;

impl<'db> super::cyclic::HasIdentity<'db> for TypeVarInstance<'db> {
    type Id = Self;

    fn to_identity(&self, _db: &'db dyn Db) -> Self::Id {
        *self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use ruff_db::testing::assert_function_query_was_not_run_by_name;

    use crate::db::tests::setup_db;

    fn bound_typevar<'db>(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        name: &'static str,
        kind: TypeVarKind<'db>,
        bound_or_constraints: Option<TypeVarBoundOrConstraintsEvaluation<'db>>,
        freshness: TypeVarNonce,
    ) -> BoundTypeVarInstance<'db> {
        let identity = TypeVarIdentity::new(db, Name::new_static(name), None, kind);
        let typevar = TypeVarInstance::new(
            db,
            identity,
            bound_or_constraints,
            None,
            Some(TypeVarVariance::Invariant),
            None,
        );
        BoundTypeVarInstance::new(
            db,
            typevar,
            BindingContext::Synthetic(env.program(db)),
            None,
            freshness,
        )
    }

    #[test]
    fn typevar_set_empty_set_is_none() {
        let db = setup_db();
        let db = &db;
        let env = db.program_environment();
        let typevar = BoundTypeVarInstance::synthetic(
            db,
            &env,
            Name::new_static("T"),
            TypeVarVariance::Invariant,
        );
        let inferable = TypeVarSet::from_typevars(db, []);

        assert_eq!(inferable, TypeVarSet::None);
        assert_eq!(inferable.iter(db).count(), 0);
        assert!(!typevar.is_inferable(db, inferable));
        assert!(!typevar.identity(db).is_inferable(db, inferable));
    }

    #[test]
    fn typevar_set_keeps_first_instance_for_each_identity() {
        let mut db = setup_db();
        db.clear_salsa_events();
        let env = db.program_environment();

        // The synthetic lazy bound has no definition, so it is equivalent to the implicit
        // `object` upper bound represented eagerly below.
        let lazy = bound_typevar(
            &db,
            &env,
            "T",
            TypeVarKind::Pep695TypeVar,
            Some(TypeVarBoundOrConstraintsEvaluation::LazyUpperBound),
            TypeVarNonce::NONE,
        );
        let eager = bound_typevar(
            &db,
            &env,
            "T",
            TypeVarKind::Pep695TypeVar,
            Some(TypeVarBoundOrConstraints::UpperBound(Type::object()).into()),
            TypeVarNonce::NONE,
        );
        let u = BoundTypeVarInstance::synthetic(
            &db,
            &env,
            Name::new_static("U"),
            TypeVarVariance::Invariant,
        );
        let v = BoundTypeVarInstance::synthetic(
            &db,
            &env,
            Name::new_static("V"),
            TypeVarVariance::Invariant,
        );

        assert_ne!(lazy, eager);
        assert_eq!(lazy.identity(&db), eager.identity(&db));

        let left = TypeVarSet::from_typevars(&db, [lazy, u, eager]);
        let right = TypeVarSet::from_typevars(&db, [eager, v, lazy]);
        let merged = left.merge(&db, right);

        assert_eq!(left.iter(&db).collect::<Vec<_>>(), [lazy, u]);
        assert_eq!(right.iter(&db).collect::<Vec<_>>(), [eager, v]);
        assert_eq!(merged.iter(&db).collect::<Vec<_>>(), [lazy, u, v]);
        assert_eq!(merged, TypeVarSet::from_typevars(&db, [lazy, u, v]));
        assert!(lazy.is_inferable(&db, merged));
        assert!(eager.is_inferable(&db, merged));
        assert_eq!(merged.display(&db), "[T, U, V]");

        let events = db.take_salsa_events();
        assert_function_query_was_not_run_by_name(&db, "lazy_bound_unchecked", None, &events);
    }

    #[test]
    fn typevar_set_distinguishes_fresh_and_paramspec_identities() {
        let db = setup_db();
        let db = &db;
        let env = db.program_environment();
        let typevar = bound_typevar(
            db,
            &env,
            "T",
            TypeVarKind::Pep695TypeVar,
            None,
            TypeVarNonce::NONE,
        );
        let fresh = bound_typevar(
            db,
            &env,
            "T",
            TypeVarKind::Pep695TypeVar,
            None,
            TypeVarNonce::NONE.increment(),
        );
        let paramspec = bound_typevar(
            db,
            &env,
            "P",
            TypeVarKind::Pep695ParamSpec,
            None,
            TypeVarNonce::NONE,
        );
        let args = paramspec.with_paramspec_attr(db, ParamSpecAttrKind::Args);
        let kwargs = paramspec.with_paramspec_attr(db, ParamSpecAttrKind::Kwargs);

        let inferable = TypeVarSet::from_typevars(db, [typevar, fresh, args, kwargs]);
        assert_eq!(
            inferable.iter(db).collect::<Vec<_>>(),
            [typevar, fresh, args, kwargs]
        );
        assert!(typevar.is_inferable(db, inferable));
        assert!(fresh.is_inferable(db, inferable));
        assert!(args.is_inferable(db, inferable));
        assert!(kwargs.is_inferable(db, inferable));
        assert!(!paramspec.is_inferable(db, inferable));

        let paramspec_only = TypeVarSet::from_typevars(db, [paramspec]);
        assert!(args.identity(db).binder().is_inferable(db, paramspec_only));
        assert!(
            kwargs
                .identity(db)
                .binder()
                .is_inferable(db, paramspec_only)
        );
    }
}
