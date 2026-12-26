use std::borrow::Cow;

use crate::place::TypeOrigin;
use crate::types::anon_named_tuple::expected_anon_named_tuples;
use crate::types::generics::Specialization;
use crate::types::{DynamicType, KnownClass, Type, TypeMapping, UnionType};
use crate::{Db, ProgramEnvironment};

/// Where a [`TypeContext`] came from, when it is a call argument's parameter type.
#[derive(
    Default, Copy, Clone, Debug, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue,
)]
pub(crate) enum ArgumentContextOrigin {
    /// Not a call argument's parameter type, or one the call left unspecialized.
    #[default]
    External,
    /// A generic call's parameter type specialized by this very argument. Such a context is not
    /// an external observer of the argument's type, so it must not adopt and lock a fluid
    /// specialization.
    Solved,
    /// basedpython: as [`Self::Solved`], and the parameter spells the class's type argument out
    /// rather than naming it with a type variable (see [`Type::prescribes_type_arguments`]). The
    /// context then states what the parameter demands rather than what the argument holds, so a
    /// fluid specialization must not read a widening out of it either.
    Prescribed,
    /// basedpython: as [`Self::Solved`], and the parameter is an anonymous named tuple with a type
    /// variable in it, `(a: T)`. The type of a field was solved from what a literal has there.
    SolvedFields,
}

impl ArgumentContextOrigin {
    /// the origin of the type of a parameter that is written as `parameter`, once the call has
    /// specialized it
    pub(crate) fn of_specialized_parameter<'db>(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        parameter: Type<'db>,
    ) -> Self {
        if parameter.prescribes_type_arguments(db, env) {
            Self::Prescribed
        } else if expected_anon_named_tuples(db, env, parameter)
            .iter()
            .any(|(_, spec)| {
                spec.fields(db)
                    .iter()
                    .any(|field| field.ty.has_typevar(db, env))
            })
        {
            Self::SolvedFields
        } else {
            Self::Solved
        }
    }

    /// whether the context was solved from the argument it types
    const fn is_solved_from_argument(self) -> bool {
        !matches!(self, Self::External)
    }

    /// whether the parameter spells the class's type argument out
    pub(crate) const fn prescribes_type_arguments(self) -> bool {
        matches!(self, Self::Prescribed)
    }
}

/// How an expression can use its expected type.
#[derive(Clone, Copy)]
pub(crate) enum ExpectedTypeUse {
    /// Inference of the expression or its children may depend on the expected type.
    InferExpression,
    /// Context can affect how we interpret the value but cannot influence its children.
    InterpretValue,
}

impl ExpectedTypeUse {
    /// Can specializing the parameter type affect inference of this argument?
    pub(crate) fn needs_parameter_type<'db>(self, db: &'db dyn Db, ty: Type<'db>) -> bool {
        match self {
            Self::InferExpression => true,
            Self::InterpretValue => can_contextualize_value(db, ty),
        }
    }
}

/// Returns whether a parameter type could affect the interpretation of a value.
///
/// Specializing `Sequence[T]` only changes its type arguments. A top-level `T`
/// can become a `TypeForm`, a literal that prevents promotion, or a target
/// like `type[list[str]]` that specializes a class object.
fn can_contextualize_value<'db>(db: &'db dyn Db, ty: Type<'db>) -> bool {
    #[salsa::tracked(returns(copy), cycle_result = |_, _, _| true, heap_size = ruff_memory_usage::heap_size)]
    fn union_can_contextualize_value<'db>(db: &'db dyn Db, union: UnionType<'db>) -> bool {
        union
            .elements(db)
            .iter()
            .any(|&ty| can_contextualize_value(db, ty))
    }

    match ty.resolve_type_alias(db) {
        Type::NominalInstance(_) | Type::ProtocolInstance(_) | Type::Dynamic(_) | Type::Never => {
            false
        }
        Type::Union(union) => union_can_contextualize_value(db, union),
        _ => true,
    }
}

/// The kind of type context constraint being provided.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) enum TypeContextKind {
    /// A concrete expected type, whether explicitly declared, or inferred through previous assignments.
    Expected {
        /// Whether the type context should provide a solver preference in the case that the
        /// declared and inferred solutions are mutually assignable.
        prefer: bool,

        /// Whether this context originated from an annotated assignment.
        from_annotated_assignment: bool,
    },

    /// The type of another operand in a boolean or conditional expression. A fresh
    /// collection can use the peer's element types without being assignable to the peer.
    CollectionPeer,

    /// A constraint originating from inference evidence.
    ///
    /// During generic call inference, constraints inferred from call arguments are provided as
    /// type context for subsequent inference attempts during fixpoint iteration.
    Inferred,

    /// The declared upper bound of a type variable.
    ///
    /// Note that unlike a declared type, the upper bound of a type variable acts only as a validity
    /// constraint, and does not provide a preferred specialization. A validity constraint is also not
    /// used to solve otherwise unconstrained type variables.
    Validity,
}

impl TypeContextKind {
    pub(crate) fn preference() -> Self {
        Self::Expected {
            prefer: true,
            from_annotated_assignment: false,
        }
    }

    pub(crate) fn annotated_assignment() -> Self {
        Self::Expected {
            prefer: true,
            from_annotated_assignment: true,
        }
    }
}

/// The type context for a given expression, e.g., the type annotation
/// in an annotated assignment.
///
/// Knowing the outer type context when inferring an expression can enable
/// more precise inference results, aka "bidirectional type inference".
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) struct TypeContext<'db> {
    /// Read through [`Self::expected_type`] rather than directly: for a callee it
    /// describes the *result* of the call, not the callee itself.
    target: Option<Type<'db>>,
    /// Retain literal types when solving an inferred specialization. Used for fluid
    /// specialization candidates, whose literal types are promoted lazily on the first
    /// widening event rather than at creation time.
    pub(crate) preserve_literals: bool,
    /// How this context relates to the argument expression it is used to infer.
    pub(crate) argument_origin: ArgumentContextOrigin,
    /// basedpython: [`Self::target`] is then the expected type of the value a *call*
    /// of this expression produces, carried into the callee so that
    /// [context-sensitive resolution] reaches a constructor
    /// (`s: Shape = Circle(2.0)`). It is not an expected type of the callee itself,
    /// so only that resolution reads it.
    ///
    /// A flag rather than a second `Option<Type>` because [`TypeContext`] is
    /// passed by value through every frame of expression inference: growing it
    /// costs ~8% of the recursion budget, which the deep-binop stack canaries
    /// (`can_handle_large_binop_expressions`, `pull_diagnostics::stack_size`)
    /// measure. This fits in the padding the flags above already occupy.
    ///
    /// [context-sensitive resolution]: crate::types::context_sensitive
    describes_call_result: bool,
    /// basedpython: the expected type is a type variable of an enclosing generic call that the
    /// call has not solved *yet*: the argument is being inferred in the first round of that call's
    /// fixpoint iteration, before any argument has supplied evidence, or the argument of a call
    /// that is itself inferred under a pending context. [`Self::target`] is then `None`, as for an
    /// argument with no context at all, but a later round of the enclosing call infers the
    /// argument again with the solution. an answer that only holds because nothing was expected
    /// (an unsolved class type parameter read as `Never`) is provisional here, see
    /// [`Self::is_pending`]
    pending: bool,
    kind: TypeContextKind,
}

impl Default for TypeContext<'_> {
    fn default() -> Self {
        Self::preference(None)
    }
}

impl<'db> TypeContext<'db> {
    pub(crate) fn new(expected_type: Option<Type<'db>>, kind: TypeContextKind) -> Self {
        Self {
            target: Self::without_unspecialized_marker(expected_type),
            preserve_literals: false,
            argument_origin: ArgumentContextOrigin::External,
            describes_call_result: false,
            pending: false,
            kind,
        }
    }

    /// basedpython: as [`Self::new`], for the parameter type of an argument that a later round of
    /// generic call inference infers again: one in the first round of the call's fixpoint
    /// iteration, or any argument of a call that is itself inferred under a
    /// [pending](Self::is_pending) context (`call_pending`). in the first case only a parameter
    /// that is still the bare unspecialized marker gives a pending context
    pub(crate) fn provisional_argument(
        expected_type: Option<Type<'db>>,
        kind: TypeContextKind,
        call_pending: bool,
    ) -> Self {
        Self {
            pending: call_pending
                || expected_type == Some(Type::Dynamic(DynamicType::UnspecializedTypeVar)),
            ..Self::new(expected_type, kind)
        }
    }

    /// During generic call argument inference, type variables that cannot yet be specialized are
    /// replaced by `UnspecializedTypeVar`. This marker intentionally carries neither type-variable
    /// identity nor a concrete expected type, and so it should not be treated as a useful constraint.
    ///
    /// This deliberately matches only the bare marker: a partially specialized context such as
    /// `list[UnspecializedTypeVar | int]` still carries useful structure and concrete type
    /// information.
    fn without_unspecialized_marker(expected_type: Option<Type<'db>>) -> Option<Type<'db>> {
        expected_type.filter(|ty| *ty != Type::Dynamic(DynamicType::UnspecializedTypeVar))
    }

    pub(crate) fn preference(expected_type: Option<Type<'db>>) -> Self {
        Self::new(expected_type, TypeContextKind::preference())
    }

    pub(super) fn annotated_assignment(expected_type: Option<Type<'db>>) -> Self {
        Self::new(expected_type, TypeContextKind::annotated_assignment())
    }

    fn expected(expected_type: Option<Type<'db>>) -> Self {
        Self::new(
            expected_type,
            TypeContextKind::Expected {
                prefer: false,
                from_annotated_assignment: false,
            },
        )
    }

    pub(super) fn from_origin(ty: Type<'db>, origin: TypeOrigin) -> Self {
        match origin {
            TypeOrigin::Declared => Self::preference(Some(ty)),
            // Later assignments are validated against the type of an inferred attribute, but it
            // does not provide a declared type preference, allowing the type of the attribute to
            // be overwritten by a gradual type.
            TypeOrigin::Inferred => Self::expected(Some(ty)),
        }
    }

    /// The type this expression is expected to have, if any.
    pub(crate) fn expected_type(self) -> Option<Type<'db>> {
        if self.describes_call_result {
            return None;
        }
        self.target
    }

    pub(crate) fn kind(self) -> TypeContextKind {
        self.kind
    }

    /// basedpython: whether a later round of an enclosing generic call will supply the expected
    /// type this context does not have yet. inference that would read "nothing expected" as
    /// "nothing will ever reach this" answers [`DynamicType::PendingTypeVar`] instead, so the
    /// answer neither counts as the enclosing call's evidence nor reaches its solved
    /// specialization
    pub(crate) fn is_pending(self) -> bool {
        self.pending
    }

    /// basedpython: this context, for a value that is made of nothing, such as `[]` or `set()`.
    /// nothing but the context says what it holds, so a part of the context that an enclosing
    /// generic call has yet to solve is `Never`: `[]` given to a `list[(T, int)]` is a
    /// `list[(Never, int)]`
    pub(super) fn for_empty_value(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Self {
        let solution = if self.is_pending() {
            Type::Dynamic(DynamicType::PendingTypeVar)
        } else {
            Type::Never
        };
        let solve = |member: Type<'db>| {
            // a call takes any value for a whole type variable
            if member == Type::Dynamic(DynamicType::UnspecializedTypeVar) {
                return member;
            }
            member.apply_type_mapping(
                db,
                env,
                &TypeMapping::SolveUnspecialized(solution),
                TypeContext::default(),
            )
        };
        self.map(|expected| match expected {
            Type::Union(union) => union.map(db, env, |member| solve(*member)),
            _ => solve(expected),
        })
    }

    pub(super) fn is_inferred(self) -> bool {
        matches!(self.kind, TypeContextKind::Inferred)
    }

    pub(super) fn is_from_annotated_assignment(self) -> bool {
        matches!(
            self.kind,
            TypeContextKind::Expected {
                from_annotated_assignment: true,
                ..
            }
        )
    }

    pub(crate) fn should_prefer_expected_type(self) -> bool {
        match self.kind {
            TypeContextKind::Expected { prefer, .. } => prefer,
            // Preserve the type inferred from a peer or from other arguments in the
            // previous fixpoint round.
            TypeContextKind::CollectionPeer | TypeContextKind::Inferred => true,
            TypeContextKind::Validity => false,
        }
    }

    /// basedpython: this context as it reaches the *callee* of a call — the
    /// expected type describes the call's result, not the callee, so it is marked
    /// [`Self::describes_call_result`], which hides it from [`Self::expected_type`]
    /// and leaves only context-sensitive resolution reading it
    pub(super) fn for_callee(self) -> Self {
        Self {
            target: self.expected_type(),
            describes_call_result: true,
            ..Self::default()
        }
    }

    /// Whether this context was solved from the argument expression it types.
    pub(super) const fn inferred_from_argument(self) -> bool {
        self.argument_origin.is_solved_from_argument()
    }

    /// basedpython: whether this context is the type of a parameter `(a: T)`, whose fields were
    /// solved from the literal it types
    pub(super) const fn has_solved_fields(self) -> bool {
        matches!(self.argument_origin, ArgumentContextOrigin::SolvedFields)
    }

    /// Whether the parameter this context came from spells the class's type argument out.
    pub(super) const fn prescribes_type_arguments(self) -> bool {
        self.argument_origin.prescribes_type_arguments()
    }

    /// basedpython: whether this context earns a query key of its own
    ///
    /// the key an annotated inference runs under is *interned*, so a context that differs from the
    /// one the last round used is a different query, carrying a `Type::divergent` initial value
    /// named after it. a context holding a divergence marker closes that into a loop: the marker is
    /// named after the query, the query is named by the key, and the key holds the marker — so a
    /// cycle interns one more key every round and never reaches a fixed point, however settled the
    /// types it is computing already are
    ///
    /// a marker is the cycle's stand-in for a type it has not reached yet, which is no guidance at
    /// all, so the context is dropped and the expression is inferred bare. the next round drops the
    /// same context and asks for the same bare key, unchanged
    pub(super) fn is_worth_interning(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> bool {
        self.expected_type()
            .is_some_and(|expected| !expected.mentions_divergence(db, env))
    }

    /// basedpython: the expected type a bare name in this context resolves
    /// against — the expected type, or the result type of the call this expression
    /// is the callee of
    pub(crate) fn context_sensitive_target(self) -> Option<Type<'db>> {
        self.target
    }

    /// If the expected type is a specialized instance of the given `KnownClass`, returns the
    /// specialization.
    pub(super) fn known_specialization(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        known_class: KnownClass,
    ) -> Option<Specialization<'db>> {
        self.expected_type()
            .and_then(|ty| ty.known_specialization(db, env, known_class))
    }

    /// basedpython: unlike [`Self::with_expected_type`], the context keeps saying where it came
    /// from, since mapping the expected type does not change that
    pub(super) fn map(self, f: impl FnOnce(Type<'db>) -> Type<'db>) -> Self {
        Self {
            target: Self::without_unspecialized_marker(self.target.map(f)),
            ..self
        }
    }

    /// A context of the same kind for another expected type.
    ///
    /// basedpython: the remaining fields say where *this* context came from — a call argument's
    /// solved parameter, a fluid candidate's creation, a callee's call result — which is not
    /// where the new expected type came from, so they are not carried over. whether the context
    /// is [pending](Self::is_pending) says which round of an enclosing call infers the expression,
    /// which holds for the expressions inside it too, so that is kept
    pub(crate) fn with_expected_type(self, expected_type: Option<Type<'db>>) -> Self {
        Self {
            pending: self.pending,
            ..Self::new(expected_type, self.kind)
        }
    }

    pub(super) fn is_typealias(&self) -> bool {
        self.expected_type()
            .is_some_and(|ty| ty.is_typealias_special_form())
    }

    /// If the expected type is a union, returns the target elements that it can be narrowed to.
    pub(super) fn narrow_targets(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<Cow<'db, [Type<'db>]>> {
        let union = self.expected_type()?.as_union_like(db)?;

        let targets = if union.has_aliases(db) {
            let expanded = union.expand_aliases(db, env);
            if let Some(union) = expanded.as_union_like(db) {
                Cow::Borrowed(union.elements(db))
            } else {
                Cow::Owned(vec![expanded])
            }
        } else {
            Cow::Borrowed(union.elements(db))
        };

        // TODO: We could theoretically attempt to narrow to every element of
        // the power set of this union. However, this leads to an exponential
        // explosion of inference attempts, and is rarely needed in practice.
        Some(targets)
    }
}

impl<'db> From<Type<'db>> for TypeContext<'db> {
    fn from(expected_type: Type<'db>) -> Self {
        Self::preference(Some(expected_type))
    }
}
