//! _Signatures_ describe the expected parameters and return type of a function or other callable.
//! Overloads and unions add complexity to this simple description.
//!
//! In a call expression, the type of the callable might be a union of several types. The call must
//! be compatible with _all_ of these types, since at runtime the callable might be an instance of
//! any of them.
//!
//! Each of the atomic types in the union must be callable. Each callable might be _overloaded_,
//! containing multiple _overload signatures_, each of which describes a different combination of
//! argument types and return types. For each callable type in the union, the call expression's
//! arguments must match _at least one_ overload.

use crate::ProgramEnvironment;
use std::cell::LazyCell;
use std::fmt;
use std::num::NonZeroU32;
use std::slice::Iter;
use std::sync::Arc;

use itertools::{Either, EitherOrBoth, Itertools};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::{SmallVec, smallvec_inline};

use super::{
    DynamicType, IntersectionType, Type, TypeVarVariance, UnionType, any_over_type, semantic_index,
};
use crate::types::UnpackedKwargs;
use crate::types::callable::walk_callable_type;
use crate::types::constraints::{
    CandidateSolutions, CollectConstraints, ConstraintGoal, ConstraintProvenance, ConstraintSet,
    ConstraintSetBuilder, Construction, ConstructionBudget, IteratorConstraintsExtension,
    ReportDiagnostics,
};
use crate::types::cyclic::ActiveRecursionDetector;
use crate::types::function::{
    FunctionType, OverloadLiteral, compose_applied_specializations, deferred_assertion_guards,
    is_overload_or_abstractmethod, walk_function_type,
};
use crate::types::generics::{
    AliasPolicy, ApplySpecialization, GenericContext, Specialization, SpecializationBuilder,
    TypeVarInference, walk_generic_context,
};
use crate::types::gradual::GradualReading;
use crate::types::infer::{
    TypeExpressionFlags, infer_deferred_types, infer_function_default_types, original_class_type,
};
use crate::types::inferred_signature::inferred_parameter_type;
use crate::types::instance::ProtocolInstanceType;
use crate::types::relation::{
    RelationVisitors, TypeRelation, TypeRelationChecker, TypeVarEvaluation, try_constraint,
};
use crate::types::repeated_underscore::LoweredParameters;
use crate::types::tuple::{Tuple, TupleSpec, TupleSpecBuilder, TupleType, VariableSegment};
use crate::types::typed_dict::unpacked_typed_dict_from_kwargs_annotation;
use crate::types::typevar::{
    MAX_TYPEVAR_FRESHNESS_DELTA, TypeVarFreshening, TypeVarInstance, TypeVarKind, TypeVarSet,
    freshening_delta,
};
use crate::types::visitor::{TypeCollector, TypeVisitor, walk_type_with_recursion_guard};
use crate::types::{
    ApplyTypeMappingVisitor, BindingContext, BoundTypeVarIdentity, BoundTypeVarInstance,
    CallableType, ClassLiteral, ErrorContext, ErrorContextTree, FindLegacyTypeVarsVisitor,
    KnownClass, MaterializationKind, NumericPromotion, ParamSpecAttrKind, ParamSpecValue,
    ParameterDescription, SelfBinding, SelfTypeVarOrigin, TypeContext, TypeMapping,
    TypeVarBoundOrConstraints, TypedDictType, UnionBuilder, VarianceContext, VarianceInferable,
    VarianceTerm, infer_complete_scope_types, todo_type,
};
use crate::{Db, FxOrderSet};
use ruff_db::parsed::parsed_module;
use ruff_python_ast::helpers::ReturnGuardForm;
use ruff_python_ast::{self as ast, CallableParameterModifiers, ParameterBorrow, name::Name};
use ruff_text_size::Ranged;
use std::borrow::Cow;
use ty_module_resolver::{SearchPath, file_to_module};
use ty_python_core::SemanticIndex;
use ty_python_core::definition::{Definition, DefinitionKind, ParameterDefinitionNodeKind};
use ty_python_core::scope::{NodeWithScopeRef, ScopeId};

/// Selects which binding context to use for type variables that only appear in a return-position
/// `Callable`.
#[derive(Debug, Copy, Clone, Eq, Hash, PartialEq)]
pub(super) enum ReturnCallableTypeVarScope {
    /// Keep the type variables bound to the function's lexical generic context.
    Lexical,
    /// Move the type variables to the returned `Callable`'s generic context.
    Public,
}

/// basedpython: whether a type variable that only appears in the callable `definition` returns
/// stays bound to `definition`, rather than moving onto that callable.
///
/// The module that declares the function governs it. The standard library's stubs additionally
/// need their own setting, because typeshed is written for the reading that moves the type
/// variable.
///
/// Every type parameter of a `type def` stays bound to it, since `[]` gives each one its argument.
fn lexical_return_callable_typevars<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    function: &ast::StmtFunctionDef,
) -> bool {
    if ast::helpers::is_type_def(function) {
        return true;
    }
    let settings = db.analysis_settings(definition.file(db));
    if !settings.lexical_return_callable_typevars {
        return false;
    }
    let is_typeshed = file_to_module(db, definition.program_file(db).resolver_file(db))
        .and_then(|module| module.search_path(db))
        .is_some_and(SearchPath::is_standard_library);
    !is_typeshed || settings.lexical_return_callable_typevars_in_typeshed
}

/// Infer the type of a parameter or return annotation in a function signature.
///
/// This is very similar to `definition_expression_type`, but knows that `TypeInferenceBuilder`
/// will always infer the parameters and return of a function in its PEP-695 typevar scope, if
/// there is one; otherwise they will be inferred in the function definition scope, but will always
/// be deferred. (This prevents spurious salsa cycles when we need the signature of the function
/// while in the middle of inferring its definition scope — for instance, when applying
/// decorators.)
pub(super) fn function_signature_expression_type<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    expression: &ast::Expr,
) -> Type<'db> {
    let file = definition.program_file(db);
    let index = semantic_index(db, file);
    let file_scope = index.expression_scope_id(expression);
    let scope = file_scope.to_scope_id(db, file);
    if scope == definition.scope(db) {
        // expression is in the function definition scope, but always deferred
        infer_deferred_types(db, definition).expression_type(expression)
    } else {
        // expression is in the PEP-695 type params sub-scope
        infer_complete_scope_types(db, scope).expression_type(expression)
    }
}

/// The signature of a single callable. If the callable is overloaded, there is a separate
/// [`Signature`] for each overload.
#[derive(Clone, Debug, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub struct CallableSignature<'db> {
    /// The signatures of each overload of this callable. Will be empty if the type is not
    /// callable.
    pub(crate) overloads: SmallVec<[Signature<'db>; 1]>,
}

fn merge_receiver_constraints<'db>(
    first: Option<&ReceiverConstraints<'db>>,
    second: Option<&ReceiverConstraints<'db>>,
) -> Option<ReceiverConstraints<'db>> {
    match (first, second) {
        (None, None) => None,
        (Some(constraints), None) | (None, Some(constraints)) => Some((*constraints).clone()),
        (Some(first), Some(second)) => Some(ReceiverConstraints {
            impossible: first.impossible || second.impossible,
            relations: first
                .relations
                .iter()
                .chain(&second.relations)
                .copied()
                .unique()
                .collect(),
        }),
    }
}

impl<'db> CallableSignature<'db> {
    /// basedpython: the keyword parameters a decorator adds to those of the function it is
    /// given: `k` for one declared `[P: (*: *, **: *), R](fn: (**P) -> R) -> (**P, k: K) -> R`.
    /// empty for a decorator of any other shape
    pub(super) fn keyword_parameters_added_to_pack(
        &self,
        db: &'db dyn Db,
    ) -> &'db [Parameter<'db>] {
        let [decorator] = self.overloads.as_slice() else {
            return &[];
        };
        let Some(function) = decorator.parameters.iter().next() else {
            return &[];
        };
        let (Type::Callable(taken), Type::Callable(returned)) =
            (function.annotated_type(), decorator.return_ty)
        else {
            return &[];
        };
        let ([taken], [returned]) = (
            taken.signatures(db).overloads.as_slice(),
            returned.signatures(db).overloads.as_slice(),
        ) else {
            return &[];
        };
        match (
            taken.parameters.as_paramspec_with_prefix(),
            returned.parameters.as_paramspec_with_suffix(),
        ) {
            (Some(([], pack)), Some(([], returned_pack, added)))
                if pack.is_same_typevar_as(db, returned_pack) =>
            {
                added
            }
            _ => &[],
        }
    }

    pub(crate) fn single(signature: Signature<'db>) -> Self {
        Self {
            overloads: smallvec_inline![signature],
        }
    }

    pub(crate) fn bottom() -> Self {
        Self::single(Signature::bottom())
    }

    /// the signature a function has while the cycle computing it is still in progress
    ///
    /// basedpython: its return type is the cycle's own unmaterialized marker, the same value
    /// [`inferred_return_type`](crate::types::inferred_signature::inferred_return_type) starts
    /// from. a body that calls its own function reaches the return type through whichever of the
    /// two queries the cycle re-enters first, and that depends on where checking started: a call
    /// from the module body enters through this signature, a check of the function's own body
    /// through the return type. upstream starts this one from a bottom-materialized marker, which
    /// behaves as `Never` and so drops out of the first union it meets — and with it the only
    /// record that the return type was defined in terms of itself. a float doubled on every round
    /// then never widens, and the query iterates until salsa gives up
    pub(crate) fn cycle_initial(id: salsa::Id) -> Self {
        Self::single(Signature::new(Parameters::bottom(), Type::divergent(id)))
    }

    fn is_cycle_initial(&self) -> bool {
        matches!(
            self.overloads.as_slice(),
            [signature]
                if signature.generic_context.is_none()
                    && signature.definition.is_none()
                    && signature.parameters.is_bottom()
                    && signature.return_ty.is_divergent()
        )
    }

    /// Creates a new `CallableSignature` from an iterator of [`Signature`]s. Returns a
    /// non-callable signature if the iterator is empty.
    pub(crate) fn from_overloads<I>(overloads: I) -> Self
    where
        I: IntoIterator<Item = Signature<'db>>,
    {
        Self {
            overloads: overloads.into_iter().collect(),
        }
    }

    pub(crate) fn iter(&self) -> std::slice::Iter<'_, Signature<'db>> {
        self.overloads.iter()
    }

    /// basedpython: each overload with the parameters [`Parameters::keyword_projection`] gives it
    pub(crate) fn keyword_projection(&self, db: &'db dyn Db) -> Self {
        Self::from_overloads(self.overloads.iter().map(|signature| {
            let parameters = signature
                .parameters
                .keyword_projection(db, signature.generic_context);
            signature.clone().with_parameters(parameters)
        }))
    }

    /// Whether the parameter lists rule out subtyping in both directions, even
    /// after bottom materialization.
    pub(super) fn has_incomparable_parameters(&self, other: &Self) -> bool {
        let ([left], [right]) = (self.overloads.as_slice(), other.overloads.as_slice()) else {
            return false;
        };
        let (left, right) = (left.parameters(), right.parameters());
        if !left.is_standard() || !right.is_standard() {
            return false;
        }

        for pair in left.iter().zip_longest(right.iter()) {
            match pair {
                EitherOrBoth::Both(a, b) if a.is_positional() && b.is_positional() => {
                    if let (Some(x), Some(y)) = (a.keyword_name(), b.keyword_name())
                        && x != y
                    {
                        // An optional slot can be omitted if another parameter accepts the keyword.
                        return !a.has_default() && !b.has_default();
                    }
                }
                EitherOrBoth::Left(extra) | EitherOrBoth::Right(extra) => {
                    return extra.is_positional() && !extra.has_default();
                }
                EitherOrBoth::Both(..) => break,
            }
        }
        false
    }

    /// Returns the union of all overload return types, or `Unknown` if there are no overloads.
    pub(crate) fn overload_return_type_or_unknown(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Type<'db> {
        match self.overloads.as_slice() {
            [] => Type::unknown(),
            [signature] => signature.return_ty,
            overloads => {
                UnionType::from_elements(db, env, overloads.iter().map(|sig| sig.return_ty))
            }
        }
    }

    /// Replaces each overload's `*args` annotation when `map` returns a type.
    pub(super) fn map_variadic_types(
        &self,
        mut map: impl FnMut(Type<'db>) -> Option<Type<'db>>,
    ) -> Self {
        let mut signature = self.clone();

        for overload in &mut signature.overloads {
            if let Some((index, args)) = overload.parameters.variadic()
                && let Some(ty) = map(args.annotated_type())
            {
                Arc::make_mut(&mut overload.parameters.data).value[index].annotated_type = ty;
            }
        }

        signature
    }

    pub(crate) fn with_inherited_generic_context(
        &self,
        db: &'db dyn Db,
        inherited_generic_context: GenericContext<'db>,
    ) -> Self {
        Self::from_overloads(self.overloads.iter().map(|signature| {
            signature
                .clone()
                .with_inherited_generic_context(db, inherited_generic_context)
        }))
    }

    pub(super) fn freshen_for_owner_specialization(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        specialization: Specialization<'db>,
    ) -> Self {
        Self::from_overloads(
            self.overloads.iter().map(|signature| {
                signature.freshen_for_owner_specialization(db, env, specialization)
            }),
        )
    }

    /// Keeps the first source declaration for each distinct reduced partial signature.
    pub(super) fn from_partial_overloads(
        db: &'db dyn Db,
        overloads: impl IntoIterator<Item = Signature<'db>>,
    ) -> Self {
        let mut seen_overloads = FxHashSet::default();
        Self::from_overloads(overloads.into_iter().filter(|signature| {
            seen_overloads.insert(
                signature
                    .clone()
                    .with_definition(None)
                    .with_source_overload_index(None)
                    .with_resolved_narrowing_guards(db),
            )
        }))
    }

    pub(crate) fn cycle_normalized(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        previous: &Self,
        cycle: &salsa::Cycle,
    ) -> Self {
        // A nested query can return its cycle-initial signature after an earlier iteration saw
        // the declaration. Its synthetic parameters have no counterparts in that declaration.
        if self.is_cycle_initial() {
            return self.clone();
        }

        if previous.overloads.len() == self.overloads.len() {
            Self {
                overloads: self
                    .overloads
                    .iter()
                    .zip(previous.overloads.iter())
                    .map(|(curr, prev)| curr.cycle_normalized(db, env, prev, cycle))
                    .collect(),
            }
        } else {
            debug_assert!(previous.is_cycle_initial());
            self.clone()
        }
    }

    pub(super) fn recursive_type_normalized_impl(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        div: Type<'db>,
        nested: bool,
    ) -> Option<Self> {
        Some(Self {
            overloads: self
                .overloads
                .iter()
                .map(|signature| signature.recursive_type_normalized_impl(db, env, div, nested))
                .collect::<Option<SmallVec<_>>>()?,
        })
    }

    pub(crate) fn apply_type_mapping_impl<'a>(
        &self,
        db: &'db dyn Db,
        type_mapping: &TypeMapping<'a, 'db>,
        tcx: TypeContext<'db>,
        visitor: &ApplyTypeMappingVisitor<'_, 'db>,
    ) -> Self {
        #[expect(clippy::too_many_arguments)]
        fn try_apply_type_mapping_for_paramspec<'db>(
            db: &'db dyn Db,
            env: &ProgramEnvironment<'db>,
            self_signature: &Signature<'db>,
            prefix_parameters: &[Parameter<'db>],
            paramspec: BoundTypeVarInstance<'db>,
            suffix_parameters: &[Parameter<'db>],
            paramspec_value: ParamSpecValue<'db>,
            type_mapping: &TypeMapping<'_, 'db>,
            tcx: TypeContext<'db>,
            visitor: &ApplyTypeMappingVisitor<'_, 'db>,
        ) -> Option<CallableSignature<'db>> {
            let map_parameters = |parameters: &[Parameter<'db>]| {
                parameters
                    .iter()
                    .map(|param| param.apply_type_mapping_impl(db, env, type_mapping, tcx, visitor))
                    .collect::<Vec<_>>()
            };
            match paramspec_value {
                ParamSpecValue::ParamSpec(typevar) => {
                    let prefix_parameters = map_parameters(prefix_parameters);
                    let mut parameters = Parameters::paramspec_with_suffix(
                        db,
                        prefix_parameters,
                        typevar,
                        map_parameters(suffix_parameters),
                    );

                    // The synthesized ParamSpec parameters still correspond to the original
                    // `*args` and `**kwargs` annotations. Keep their positions for diagnostics.
                    for (parameter, source) in Arc::make_mut(&mut parameters.data)
                        .value
                        .iter_mut()
                        .zip(self_signature.parameters.iter())
                    {
                        parameter.source_parameter_index = source.source_parameter_index;
                    }

                    Some(CallableSignature::single(Signature {
                        generic_context: self_signature.generic_context.and_then(|context| {
                            type_mapping.update_signature_generic_context(db, context, visitor)
                        }),
                        definition: self_signature.definition,
                        extras: SignatureExtras::new(
                            self_signature.source_overload_index_raw(),
                            self_signature.map_receiver_constraints(
                                db,
                                env,
                                type_mapping,
                                tcx,
                                visitor,
                            ),
                            self_signature.is_paramspec_value(),
                        ),
                        parameters,
                        return_ty: if self_signature.is_paramspec_value() {
                            self_signature.return_ty
                        } else {
                            self_signature.return_ty.apply_type_mapping_impl(
                                db,
                                env,
                                type_mapping,
                                tcx,
                                visitor,
                            )
                        },
                        narrowing_guards: self_signature.narrowing_guards.clone(),
                        deferred_assertions: self_signature.deferred_assertions,
                        raises: self_signature.raises.apply_type_mapping_impl(
                            db,
                            env,
                            type_mapping,
                            tcx,
                            visitor,
                        ),
                    }))
                }
                ParamSpecValue::Callable(callable) => {
                    let is_overloaded = callable.signatures(db).overloads.len() > 1;
                    Some(CallableSignature::from_overloads(
                        callable.signatures(db).iter().map(|signature| Signature {
                            generic_context: GenericContext::merge_optional(
                                db,
                                signature.generic_context,
                                self_signature.generic_context.and_then(|context| {
                                    type_mapping
                                        .update_signature_generic_context(db, context, visitor)
                                }),
                            ),
                            // Keep the enclosing method's definition for binding `Self` and
                            // other receiver type variables after specializing its parameters.
                            definition: self_signature.definition,
                            extras: SignatureExtras::new(
                                signature.source_overload_index_raw(),
                                {
                                    let mapped = self_signature.map_receiver_constraints(
                                        db,
                                        env,
                                        type_mapping,
                                        tcx,
                                        visitor,
                                    );
                                    merge_receiver_constraints(
                                        signature.receiver_constraints(),
                                        mapped.as_ref(),
                                    )
                                },
                                self_signature.is_paramspec_value(),
                            ),
                            // a `ParamSpec` carries how its parameters are called, `context`
                            // included, and not what the captured function promises to do with
                            // the arguments: a wrapper typed `(**P) -> R` takes the same
                            // arguments, and makes no `local` / `once` promise about them
                            parameters: signature
                                .parameters()
                                .without_borrows()
                                .with_prefix(map_parameters(prefix_parameters))
                                .with_keyword_suffix(db, map_parameters(suffix_parameters)),
                            return_ty: if self_signature.is_paramspec_value() {
                                self_signature.return_ty
                            } else if is_overloaded
                                && let Type::Deferred(call) = self_signature.return_ty
                                && call.operation(db).is_call()
                            {
                                let selected = Type::Callable(CallableType::new(
                                    db,
                                    CallableSignature::single(signature.clone()),
                                    callable.kind(db),
                                ));
                                call.apply_type_mapping_impl(
                                    db,
                                    env,
                                    type_mapping,
                                    tcx,
                                    visitor,
                                    Some((paramspec, selected)),
                                )
                            } else {
                                self_signature.return_ty.apply_type_mapping_impl(
                                    db,
                                    env,
                                    type_mapping,
                                    tcx,
                                    visitor,
                                )
                            },
                            narrowing_guards: signature.narrowing_guards.clone(),
                            deferred_assertions: signature.deferred_assertions,
                            raises: signature.raises.apply_type_mapping_impl(
                                db,
                                env,
                                type_mapping,
                                tcx,
                                visitor,
                            ),
                        }),
                    ))
                }
                // Preserving intersections requires a `Type` result rather than a
                // `CallableSignature`. `Type::apply_type_mapping_impl` performs that expansion.
                ParamSpecValue::Intersection(_) => None,
            }
        }
        let env = visitor.env;

        if let TypeMapping::ApplySpecialization(specialization)
        | TypeMapping::ApplySpecializationWithMaterialization { specialization, .. } =
            type_mapping
        {
            Self::from_overloads(self.overloads.iter().flat_map(|signature| {
                if let Some((prefix, paramspec, suffix)) =
                    signature.parameters.as_paramspec_with_prefix_and_suffix()
                    && let Some(value) = specialization.get_parameter_list(db, paramspec)
                    && let Some(value) = value.as_paramspec_value(db)
                    && let Some(result) = try_apply_type_mapping_for_paramspec(
                        db,
                        env,
                        signature,
                        prefix,
                        paramspec,
                        suffix,
                        value,
                        type_mapping,
                        tcx,
                        visitor,
                    )
                {
                    result.overloads
                } else {
                    smallvec_inline![signature.apply_type_mapping_impl(
                        db,
                        type_mapping,
                        tcx,
                        visitor
                    )]
                }
            }))
        } else {
            Self::from_overloads(
                self.overloads.iter().map(|signature| {
                    signature.apply_type_mapping_impl(db, type_mapping, tcx, visitor)
                }),
            )
        }
    }

    pub(crate) fn find_legacy_typevars_impl(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        binding_context: Option<Definition<'db>>,
        typevars: &mut FxOrderSet<BoundTypeVarInstance<'db>>,
        visitor: &FindLegacyTypeVarsVisitor<'db>,
    ) {
        for signature in &self.overloads {
            signature.find_legacy_typevars_impl(db, env, binding_context, typevars, visitor);
        }
    }

    /// Binds the receiver using its runtime type while using `typing_self_type` to replace
    /// occurrences of `typing.Self`.
    ///
    /// These differ for class methods: the runtime receiver is a class object, while
    /// `typing.Self` denotes an instance of that class.
    ///
    /// Most callers should use [`Self::bind_method_receiver`] instead, which also specializes
    /// type variables determined by the receiver and filters incompatible overloads.
    pub(crate) fn bind_self_with_receiver(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        receiver_type: Option<Type<'db>>,
        typing_self_type: Option<Type<'db>>,
    ) -> Self {
        Self {
            overloads: self
                .overloads
                .iter()
                .map(|signature| {
                    signature.bind_self_with_receiver(db, env, receiver_type, typing_self_type)
                })
                .collect(),
        }
    }

    /// Binds a method receiver after specializing type variables determined by it and filtering
    /// overloads whose explicit receiver annotations are incompatible with it.
    pub(super) fn bind_method_receiver(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        receiver_type: Type<'db>,
        typing_self_type: Type<'db>,
    ) -> Self {
        let specialized = match self.overloads.as_slice() {
            [signature] => {
                if signature.has_receiver_determined_method_typevar(db, env) {
                    signature.specialize_for_bound_receiver(
                        db,
                        env,
                        receiver_type,
                        typing_self_type,
                    )
                } else {
                    None
                }
            }
            signatures
                if signatures
                    .iter()
                    .any(Signature::has_explicit_positional_receiver_annotation) =>
            {
                Some(Self::from_overloads(
                    signatures
                        .iter()
                        .filter(|signature| signature.can_bind_self_to(db, env, receiver_type))
                        .filter_map(|signature| {
                            signature.specialize_for_bound_receiver(
                                db,
                                env,
                                receiver_type,
                                typing_self_type,
                            )
                        })
                        .flat_map(|signature| signature.overloads),
                ))
            }
            _ => None,
        };

        specialized
            .as_ref()
            .unwrap_or(self)
            .bind_self_with_receiver(db, env, Some(receiver_type), Some(typing_self_type))
    }

    pub(crate) fn has_parameters(&self) -> bool {
        self.overloads
            .iter()
            .any(|signature| !signature.parameters().as_slice().is_empty())
    }

    /// Replaces `typing.Self` while supplying the runtime receiver for a previously bound
    /// explicit receiver annotation. This does not bind a visible receiver parameter.
    pub(crate) fn apply_self_with_receiver(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        receiver_type: Type<'db>,
        self_type: Type<'db>,
    ) -> Self {
        Self {
            overloads: self
                .overloads
                .iter()
                .map(|signature| {
                    signature.apply_self_with_receiver(db, env, receiver_type, self_type)
                })
                .collect(),
        }
    }

    pub(crate) fn is_single_paramspec(
        &self,
    ) -> Option<(BoundTypeVarInstance<'db>, &Signature<'db>)> {
        Self::signatures_is_single_paramspec(&self.overloads)
    }

    /// Checks whether the given slice contains a single signature, and that signature is a
    /// `ParamSpec` signature. If so, returns the [`BoundTypeVarInstance`] for the `ParamSpec`
    /// along with the signature.
    fn signatures_is_single_paramspec<'a>(
        signatures: &'a [Signature<'db>],
    ) -> Option<(BoundTypeVarInstance<'db>, &'a Signature<'db>)> {
        // TODO: This might need updating once we support `Concatenate`
        let [signature] = signatures else {
            return None;
        };
        signature
            .parameters
            .as_paramspec()
            .map(|bound_typevar| (bound_typevar, signature))
    }

    /// A `false` result guarantees that an eager comparison of these callables would produce
    /// an empty error context.
    ///
    /// The checker suppresses notes while trying individual source overloads. For a target such
    /// as `Callable[[int | bytes], str]`, the aggregate check can still explain which member of
    /// the overloads' combined return type is incompatible with `str`.
    pub(super) fn may_explain_relation_to(&self, db: &'db dyn Db, target: &Self) -> bool {
        if self.overloads.len() <= 1 {
            return true;
        }

        target.iter().any(|signature| {
            signature.supports_overload_aggregation(db, TypeVarSet::None)
                && signature
                    .single_required_positional_parameter_type()
                    .is_some_and(Type::is_union)
        }) && self
            .iter()
            .all(|signature| signature.supports_overload_aggregation(db, TypeVarSet::None))
    }

    pub(super) fn when_constraint_set_assignable_from<'c>(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        source: &[Signature<'db>],
        constraints: Construction<'_, 'c, 'db>,
        inferable: TypeVarSet<'db>,
    ) -> ConstraintSet<'db, 'c> {
        let visitors = RelationVisitors::new(constraints);
        let materialization_visitor = ApplyTypeMappingVisitor::new(env);
        let checker = TypeRelationChecker::constraint_set_assignability(
            inferable,
            &visitors,
            &materialization_visitor,
        );
        checker.check_callable_signature_pair_inner(db, source, &self.overloads)
    }
}

impl<'a, 'db> IntoIterator for &'a CallableSignature<'db> {
    type Item = &'a Signature<'db>;
    type IntoIter = std::slice::Iter<'a, Signature<'db>>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'db> VarianceInferable<'db> for &CallableSignature<'db> {
    // TODO: possibly need to replace self
    fn build_variance_term(self, context: &VarianceContext<'_, 'db>) -> VarianceTerm<'db> {
        VarianceTerm::join(
            context.db,
            self.overloads
                .iter()
                .map(|signature| signature.build_variance_term(context)),
        )
    }
}

/// The signature of one of the overloads of a callable.
#[derive(Clone, Debug, get_size2::GetSize, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub struct Signature<'db> {
    /// The type variables bound by this signature, if it is generic. Variables captured from an
    /// enclosing scope are excluded.
    pub(crate) generic_context: Option<GenericContext<'db>>,

    /// The original definition associated with this function, if available.
    /// This is useful for locating and extracting docstring information for the signature.
    pub(crate) definition: Option<Definition<'db>>,

    /// Information that is only present for overloads or signatures with a bound receiver.
    extras: Option<Box<SignatureExtras<'db>>>,

    /// Parameters, in source order.
    ///
    /// The ordering of parameters in a valid signature must be: first positional-only parameters,
    /// then positional-or-keyword, then optionally the variadic parameter, then keyword-only
    /// parameters, and last, optionally the variadic keywords parameter. Parameters with defaults
    /// must come after parameters without defaults.
    ///
    /// We may get invalid signatures, though, and need to handle them without panicking.
    parameters: Parameters<'db>,

    /// Return type. If no annotation was provided, this is `Unknown`.
    pub(crate) return_ty: Type<'db>,

    /// basedpython: the places a call to this narrows, besides the ones in
    /// [`Self::deferred_assertions`].
    pub(crate) narrowing_guards: Box<[NarrowingGuard<'db>]>,

    /// basedpython: whose assertions a call to this also makes, when it may make any that are not
    /// in [`Self::narrowing_guards`]. [`Self::all_narrowing_guards`] resolves them.
    pub(crate) deferred_assertions: Option<DeferredAssertions<'db>>,

    /// basedpython: the exceptions a call to this can raise.
    pub(crate) raises: SignatureRaises<'db>,
}

/// basedpython: the exceptions a call through a signature can raise.
///
/// A function's set is its declared `raises` clause or what its body raises, and working out the
/// second means inferring the body. A signature is built far more often than anyone compares
/// exception sets — only a callable type with a `raises` clause of its own asks — so, like
/// [`DeferredAssertions`], a function's signature records whose set it is and the comparison
/// resolves it.
#[derive(
    Clone, Copy, Debug, Default, get_size2::GetSize, PartialEq, Eq, Hash, salsa::SalsaValue,
)]
pub(crate) enum SignatureRaises<'db> {
    /// nothing is said: a callable type written without a clause
    #[default]
    Unstated,
    /// a callable type's `raises` clause
    Clause(Type<'db>),
    /// a function's, whatever its clause or body says
    Function(OverloadLiteral<'db>),
    /// a function's, as the signature it came from was specialized: `Reader[KeyError]().read`
    /// raises what `read` raises with `E` as `KeyError`
    SpecializedFunction(SpecializedRaises<'db>),
    /// a lambda's, whatever its body raises
    Lambda(ScopeId<'db>),
}

impl<'db> SignatureRaises<'db> {
    /// The set, when anything is known about it. A function's set is resolved here, with any
    /// type parameter in it standing for everything it was declared to allow, since the
    /// signature it came from no longer says what it was specialized to.
    pub(crate) fn resolve(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<Type<'db>> {
        match self {
            Self::Unstated => None,
            Self::Clause(set) => Some(set),
            Self::Function(overload) => {
                crate::types::exceptions::overload_raised_ceiling(db, env, overload, &[])
            }
            Self::SpecializedFunction(specialized) => {
                crate::types::exceptions::overload_raised_ceiling(
                    db,
                    env,
                    specialized.overload(db),
                    specialized.specializations(db),
                )
            }
            Self::Lambda(scope) => Some(crate::types::exceptions::lambda_raised_exceptions(
                db, scope,
            )),
        }
    }

    fn apply_type_mapping_impl<'a>(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        type_mapping: &TypeMapping<'a, 'db>,
        tcx: TypeContext<'db>,
        visitor: &ApplyTypeMappingVisitor<'_, 'db>,
    ) -> Self {
        let (overload, recorded): (_, &[Specialization<'db>]) = match self {
            Self::Clause(set) => {
                return Self::Clause(set.apply_type_mapping_impl(
                    db,
                    env,
                    type_mapping,
                    tcx,
                    visitor,
                ));
            }
            Self::Unstated | Self::Lambda(_) => return self,
            Self::Function(overload) => (overload, &[]),
            Self::SpecializedFunction(specialized) => {
                (specialized.overload(db), specialized.specializations(db))
            }
        };
        // anything recorded is part of the signature's identity, so only a specialization that
        // can change the set is
        match compose_applied_specializations(db, recorded, type_mapping, |specialization| {
            crate::types::exceptions::specialization_reaches_overload(db, overload, specialization)
        }) {
            Some(composed) => {
                Self::SpecializedFunction(SpecializedRaises::new(db, overload, composed))
            }
            None => self,
        }
    }
}

/// basedpython: a function's exception set together with the specializations applied to the
/// signature it belongs to — see [`SignatureRaises::SpecializedFunction`].
#[salsa::interned(debug, heap_size=ruff_memory_usage::heap_size)]
pub(crate) struct SpecializedRaises<'db> {
    #[returns(copy)]
    pub(crate) overload: OverloadLiteral<'db>,
    #[returns(deref)]
    pub(crate) specializations: Box<[Specialization<'db>]>,
}

impl get_size2::GetSize for SpecializedRaises<'_> {}

/// basedpython: the assertions a signature carries without having worked them out: the ones
/// recovered from a body that returns nothing, and the ones an override takes on from the method
/// it overrides.
///
/// Neither changes the signature's type — an assertion's return type is the `None` the body hands
/// back — and working them out means inferring what a body leaves behind wherever it returns. A
/// signature is built far more often than anyone asks what a call to it establishes: to type a
/// parameter while the body itself is being inferred, to recover a return type, to decide whether
/// a call can return at all. Working the assertions out there would nest one body's inference
/// inside the next along every chain of calls. So the signature records whose assertions they
/// are, and the ones that act on an assertion resolve them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) struct DeferredAssertions<'db> {
    /// the function whose assertions they are
    pub(crate) function: OverloadLiteral<'db>,
    /// whether the function's body is read for assertions of its own. that is decided while its
    /// signature is built, by whatever decides whether the body is read for a return type
    pub(crate) from_body: bool,
}

/// basedpython: a place a call narrows, whether the function named it or not.
///
/// `def f(x) -> x is int` and `def f(x) -> asserts x` both name the place in a return
/// annotation; a `def` that wrote no return type has the same thing recovered from its body
/// (see [`crate::types::inferred_narrowing`]). Either way the place is resolved at each call
/// site: against the argument matched to a parameter of that name (or the receiver, for the
/// first parameter of a bound method), and otherwise against a place of that name in the
/// calling scope.
#[derive(Clone, Debug, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) struct NarrowingGuard<'db> {
    /// The root name of the narrowed place.
    pub(crate) name: Name,
    /// The attribute segments below the root: `data` for `self.data`.
    pub(crate) members: Box<[Name]>,
    /// Whether the root names the function's first declared parameter, which a bound call
    /// consumes as its receiver rather than passing as an argument.
    pub(crate) root_is_first_parameter: bool,
    pub(crate) kind: NarrowingGuardKind<'db>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) enum NarrowingGuardKind<'db> {
    /// `-> place is T`: PEP 742 narrowing, applied where the call evaluates truthy.
    Predicate,
    /// `-> place is T else place is not U`: narrowed to `narrowed` where the call evaluates
    /// truthy, and away from `excluded` where it evaluates falsy. `excluded` is `None` for
    /// `else False`, where a falsy result says nothing.
    PredicateElse {
        narrowed: Type<'db>,
        excluded: Option<Type<'db>>,
    },
    /// `-> asserts place` (`is_positive`) or `-> asserts not place`: the call returns `None`,
    /// and the narrowing applies to everything that follows the call statement.
    Asserts { is_positive: bool },
    /// `-> asserts place is T` (`is_positive`) or `-> asserts place is not T`: the same reach
    /// as [`Self::Asserts`], narrowing by a type rather than by truthiness.
    AssertsType { is_positive: bool, ty: Type<'db> },
    /// basedpython: the narrowing a `def` that wrote no return type performs anyway, recovered
    /// from what its body returns — see [`crate::types::inferred_narrowing`].
    ///
    /// Unlike [`Self::Predicate`], which is a written `-> place is T` and so is symmetric by
    /// construction, the two sides are recovered separately: `return a is int and b is str` says
    /// what a truthy result means about `a` without saying anything about a falsy one.
    InferredPredicate {
        /// what the place is where the call evaluates truthy, if the body agrees on anything
        positive: Option<Type<'db>>,
        /// what it is where the call evaluates falsy
        negative: Option<Type<'db>>,
    },
    /// basedpython: the assertion a `def` that wrote no return type makes anyway, recovered from
    /// what every way out of its body establishes — see [`crate::types::inferred_narrowing`].
    ///
    /// It narrows with the same reach as [`Self::AssertsType`], but nothing was written, so a
    /// call using its value is not a misuse of an annotation.
    ///
    /// A root the body reads but does not take as a parameter is a variable of an enclosing scope,
    /// recorded as `variable_scope`, and it only tells a caller about that same variable.
    InferredAssertion {
        ty: Type<'db>,
        variable_scope: Option<ScopeId<'db>>,
    },
}

impl<'db> NarrowingGuardKind<'db> {
    /// Whether this guard narrows once the call returns, rather than where it evaluates truthy.
    pub(crate) fn is_assertion(self) -> bool {
        matches!(
            self,
            NarrowingGuardKind::Asserts { .. }
                | NarrowingGuardKind::AssertsType { .. }
                | NarrowingGuardKind::InferredAssertion { .. }
        )
    }

    /// basedpython: the `T` a recovered predicate narrows its place to where the call is truthy,
    /// when it narrows it to everything but `T` where the call is falsy — which is what a written
    /// `-> place is T` says
    pub(crate) fn symmetric_narrowing(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<Type<'db>> {
        let NarrowingGuardKind::InferredPredicate {
            positive: Some(positive),
            negative: Some(negative),
        } = self
        else {
            return None;
        };
        negative
            .is_equivalent_to(db, env, positive.negate(db, env))
            .then_some(positive)
    }

    /// This guard with `type_mapping` applied to the types it narrows by, as a signature that
    /// carries it is specialized: `-> value is S` on a method of `Suppress[S]` narrows by
    /// whatever `S` is for the instance it is called on.
    fn apply_type_mapping_impl<'a>(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        type_mapping: &TypeMapping<'a, 'db>,
        tcx: TypeContext<'db>,
        visitor: &ApplyTypeMappingVisitor<'_, 'db>,
    ) -> Self {
        let map = |ty: Type<'db>| ty.apply_type_mapping_impl(db, env, type_mapping, tcx, visitor);
        match self {
            NarrowingGuardKind::Predicate | NarrowingGuardKind::Asserts { .. } => self,
            NarrowingGuardKind::PredicateElse { narrowed, excluded } => {
                NarrowingGuardKind::PredicateElse {
                    narrowed: map(narrowed),
                    excluded: excluded.map(map),
                }
            }
            NarrowingGuardKind::AssertsType { is_positive, ty } => {
                NarrowingGuardKind::AssertsType {
                    is_positive,
                    ty: map(ty),
                }
            }
            NarrowingGuardKind::InferredPredicate { positive, negative } => {
                NarrowingGuardKind::InferredPredicate {
                    positive: positive.map(map),
                    negative: negative.map(map),
                }
            }
            NarrowingGuardKind::InferredAssertion { ty, variable_scope } => {
                NarrowingGuardKind::InferredAssertion {
                    ty: map(ty),
                    variable_scope,
                }
            }
        }
    }

    /// The types this guard narrows by, each with the variance a caller's reliance on it gives.
    ///
    /// A type the place is narrowed *to* is covariant: claiming a wider one promises less. A
    /// type the place is narrowed *away from* is contravariant: claiming a narrower one promises
    /// less. So `-> v is M else v is not S` is covariant in `M` and contravariant in `S`, and a
    /// type parameter on both sides is invariant, as it is in `-> v is T`.
    ///
    /// [`Self::Predicate`] has none here: its type is the `TypeIs` it returns.
    pub(crate) fn polarized_types(self) -> impl Iterator<Item = (Type<'db>, TypeVarVariance)> {
        let (first, second) = match self {
            NarrowingGuardKind::Predicate | NarrowingGuardKind::Asserts { .. } => (None, None),
            NarrowingGuardKind::PredicateElse { narrowed, excluded } => (
                Some((narrowed, TypeVarVariance::Covariant)),
                excluded.map(|excluded| (excluded, TypeVarVariance::Contravariant)),
            ),
            NarrowingGuardKind::AssertsType { is_positive, ty } => (
                Some((
                    ty,
                    if is_positive {
                        TypeVarVariance::Covariant
                    } else {
                        TypeVarVariance::Contravariant
                    },
                )),
                None,
            ),
            NarrowingGuardKind::InferredPredicate { positive, negative } => (
                positive.map(|ty| (ty, TypeVarVariance::Covariant)),
                negative.map(|ty| (ty, TypeVarVariance::Covariant)),
            ),
            NarrowingGuardKind::InferredAssertion { ty, .. } => {
                (Some((ty, TypeVarVariance::Covariant)), None)
            }
        };
        first.into_iter().chain(second)
    }

    /// basedpython: what a predicate whose call returns a `bool` narrows its place to where the
    /// call is truthy and where it is falsy, each `None` where it narrows nothing there.
    ///
    /// `-> place is M else place is not S` narrows the place to `M` and to everything but `S`, and
    /// `-> place is M else False` narrows it to `M` and leaves it alone where the call is falsy.
    /// a guard that is not such a predicate is `None`
    pub(crate) fn outcome_narrowing(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<(Option<Type<'db>>, Option<Type<'db>>)> {
        match self {
            NarrowingGuardKind::InferredPredicate { positive, negative } => {
                Some((positive, negative))
            }
            NarrowingGuardKind::PredicateElse { narrowed, excluded } => Some((
                Some(narrowed),
                excluded.map(|excluded| excluded.negate(db, env)),
            )),
            NarrowingGuardKind::Predicate
            | NarrowingGuardKind::Asserts { .. }
            | NarrowingGuardKind::AssertsType { .. }
            | NarrowingGuardKind::InferredAssertion { .. } => None,
        }
    }

    /// What an assertion guard establishes about its place once the call returns.
    pub(crate) fn asserted_type(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<Type<'db>> {
        match self {
            NarrowingGuardKind::Asserts { is_positive: true } => {
                Some(Type::AlwaysFalsy.negate(db, env))
            }
            NarrowingGuardKind::Asserts { is_positive: false } => {
                Some(Type::AlwaysTruthy.negate(db, env))
            }
            NarrowingGuardKind::AssertsType { is_positive, ty } => {
                Some(ty.negate_if(db, env, !is_positive))
            }
            NarrowingGuardKind::InferredAssertion { ty, .. } => Some(ty),
            NarrowingGuardKind::Predicate
            | NarrowingGuardKind::PredicateElse { .. }
            | NarrowingGuardKind::InferredPredicate { .. } => None,
        }
    }

    /// What an assertion guard claims about its place, in words: `truthy`, `` `int` ``, `` not
    /// `str` ``. `None` for a predicate, which claims nothing once the call returns.
    pub(crate) fn assertion_claim(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<String> {
        Some(match self {
            NarrowingGuardKind::Asserts { is_positive: true } => "truthy".to_string(),
            NarrowingGuardKind::Asserts { is_positive: false } => "falsy".to_string(),
            NarrowingGuardKind::AssertsType {
                is_positive: true,
                ty,
            } => format!("`{}`", ty.display(db, env)),
            NarrowingGuardKind::AssertsType {
                is_positive: false,
                ty,
            } => format!("not `{}`", ty.display(db, env)),
            // an assertion recovered from a body says what that body established, which is a type
            NarrowingGuardKind::InferredAssertion { ty, .. } => {
                format!("`{}`", ty.display(db, env))
            }
            NarrowingGuardKind::Predicate
            | NarrowingGuardKind::PredicateElse { .. }
            | NarrowingGuardKind::InferredPredicate { .. } => {
                return None;
            }
        })
    }
}

impl<'db> NarrowingGuard<'db> {
    /// The narrowed place as it is written, `x` or `self.data`
    pub(crate) fn place(&self) -> String {
        std::iter::once(self.name.as_str())
            .chain(self.members.iter().map(Name::as_str))
            .collect::<Vec<_>>()
            .join(".")
    }

    /// Whether this guard is a *written* assertion: one a return annotation declares, rather than
    /// one recovered from a body.
    pub(crate) fn is_written_assertion(&self) -> bool {
        matches!(
            self.kind,
            NarrowingGuardKind::Asserts { .. } | NarrowingGuardKind::AssertsType { .. }
        )
    }

    /// The guards named by a function's return annotation.
    ///
    /// `return_ty` is the annotation's inferred type; a predicate guard is only recognised
    /// when the annotation really did produce one, so that a `place is T` comparison which
    /// failed to resolve doesn't leave a dangling target behind.
    fn from_return_annotation(
        db: &'db dyn Db,
        definition: Definition<'db>,
        function_node: &ast::StmtFunctionDef,
        return_ty: Type<'db>,
    ) -> Box<[Self]> {
        let Some(guards) = ruff_python_ast::helpers::return_guards(function_node) else {
            return Box::default();
        };
        let first_parameter = function_node
            .parameters
            .iter()
            .next()
            .map(ast::AnyParameterRef::name);

        guards
            .into_iter()
            .filter_map(|guard| {
                let kind = match guard.form {
                    ReturnGuardForm::Asserts { is_positive } => {
                        NarrowingGuardKind::Asserts { is_positive }
                    }
                    ReturnGuardForm::AssertsType { is_positive, ty } => {
                        NarrowingGuardKind::AssertsType {
                            is_positive,
                            ty: function_signature_expression_type(db, definition, ty),
                        }
                    }
                    ReturnGuardForm::Predicate { .. } => {
                        if !matches!(return_ty, Type::TypeIs(_) | Type::TypeGuard(_)) {
                            return None;
                        }
                        NarrowingGuardKind::Predicate
                    }
                    ReturnGuardForm::PredicateElse { ty, otherwise } => {
                        let narrowed = function_signature_expression_type(db, definition, ty);
                        let excluded = otherwise.map(|excluded| {
                            function_signature_expression_type(db, definition, excluded)
                        });
                        // an `else` side ruling out what the true side leaves out is reported
                        // where it is written, and narrows nothing: it would make a call that
                        // is passed such a value neither true nor false
                        if let Some(excluded) = excluded
                            && !excluded.is_assignable_to(
                                db,
                                &ProgramEnvironment::from_definition(definition),
                                narrowed,
                            )
                        {
                            return None;
                        }
                        NarrowingGuardKind::PredicateElse { narrowed, excluded }
                    }
                };
                let (name, members) = guard.place_parts();
                Some(Self {
                    name: name.clone(),
                    members: members.into_iter().cloned().collect(),
                    root_is_first_parameter: first_parameter.is_some_and(|first| first.id == *name),
                    kind,
                })
            })
            .collect()
    }
}

/// basedpython: what a call narrows through a `TypeIs` / `TypeGuard` return, described by how
/// the caller reaches it rather than by name, so that two signatures can be compared: a
/// `def f(first, second) -> first is int` narrows a different argument than a
/// `(first, second) -> (second is int)` does, whatever its return type says
#[derive(Debug, PartialEq, Eq)]
enum NarrowedArgument<'a> {
    /// the argument a call passes for a parameter
    Parameter {
        /// where a positional argument lands on it, if one can
        position: Option<usize>,
        /// the keyword that reaches it, if one can
        keyword: Option<&'a Name>,
        /// whether it is the `**kwargs` that catches an unmatched keyword
        keyword_variadic: bool,
        members: &'a [Name],
    },
    /// the receiver a bound method was called on, which is not among its parameters
    Receiver { members: &'a [Name] },
    /// a place in the calling scope, which is not an argument at all
    Place { name: &'a Name, members: &'a [Name] },
    /// a signature with no parameter to narrow
    Nothing,
}

impl<'a> NarrowedArgument<'a> {
    fn of_parameter(index: usize, parameter: &'a Parameter<'_>, members: &'a [Name]) -> Self {
        Self::Parameter {
            position: (parameter.is_positional() || parameter.is_variadic()).then_some(index),
            keyword: parameter.keyword_name(),
            keyword_variadic: parameter.is_keyword_variadic(),
            members,
        }
    }

    /// whether a call made through a signature narrowing `self` narrows what `source`, the
    /// signature actually called, tests: every way a caller can reach the argument `self` names
    /// has to reach the one `source` names
    fn is_narrowed_by(&self, source: &NarrowedArgument<'a>) -> bool {
        match (self, source) {
            (Self::Nothing, _) => true,
            (
                Self::Parameter {
                    position,
                    keyword,
                    keyword_variadic,
                    members,
                },
                Self::Parameter {
                    position: source_position,
                    keyword: source_keyword,
                    keyword_variadic: source_keyword_variadic,
                    members: source_members,
                },
            ) => {
                position.is_none_or(|position| *source_position == Some(position))
                    && keyword.is_none_or(|keyword| *source_keyword == Some(keyword))
                    && (!keyword_variadic || *source_keyword_variadic)
                    && members == source_members
            }
            (
                Self::Receiver { members },
                Self::Receiver {
                    members: source_members,
                },
            ) => members == source_members,
            (
                Self::Place { name, members },
                Self::Place {
                    name: source_name,
                    members: source_members,
                },
            ) => name == source_name && members == source_members,
            _ => false,
        }
    }
}

impl fmt::Display for NarrowedArgument<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let path = |root: &str, members: &[Name]| {
            std::iter::once(root)
                .chain(members.iter().map(Name::as_str))
                .join(".")
        };
        match self {
            Self::Parameter {
                keyword: Some(keyword),
                members,
                ..
            } => write!(f, "`{}`", path(keyword, members)),
            Self::Parameter {
                position: Some(position),
                members,
                ..
            } => {
                write!(f, "the argument in position {}", position + 1)?;
                if !members.is_empty() {
                    write!(f, " at `{}`", path("", members))?;
                }
                Ok(())
            }
            Self::Parameter { members, .. } => write!(f, "`{}`", path("**kwargs", members)),
            Self::Receiver { members: [] } => f.write_str("the receiver"),
            Self::Receiver { members } => {
                write!(f, "the receiver at `{}`", path("", members))
            }
            Self::Place { name, members } => write!(f, "the place `{}`", path(name, members)),
            Self::Nothing => f.write_str("nothing"),
        }
    }
}

/// Signature data needed only for overload diagnostics, receiver binding, or `ParamSpec` values.
#[derive(Clone, Debug, get_size2::GetSize, PartialEq, Eq, Hash, salsa::SalsaValue)]
struct SignatureExtras<'db> {
    /// Position of this overload in the original function definition.
    ///
    /// Filtering, receiver binding, and partial application can leave a signature at a different
    /// position in the active overload list. Preserve its source position for call diagnostics.
    source_overload_index: Option<NonZeroU32>,

    /// The constraint introduced by binding an explicitly annotated receiver, if any.
    receiver_constraints: Option<ReceiverConstraints<'db>>,

    /// Whether this signature is part of the value assigned to a `ParamSpec`.
    ///
    /// `ParamSpecs` only match the parameter list of a callable, so the values assigned to them do
    /// not "have" return types. We store the return type as `Unknown`, since that is usually the
    /// correct interpretation when _forced_ to consider the non-existent return type. But many
    /// callers should instead _ignore_ the `return_ty` field of a `paramspec_value` — for
    /// instance, when visiting, mapping, or comparing types.
    is_paramspec_value: bool,
}

impl<'db> SignatureExtras<'db> {
    fn new(
        source_overload_index: Option<NonZeroU32>,
        receiver_constraints: Option<ReceiverConstraints<'db>>,
        is_paramspec_value: bool,
    ) -> Option<Box<Self>> {
        (source_overload_index.is_some() || receiver_constraints.is_some() || is_paramspec_value)
            .then(|| {
                Box::new(Self {
                    source_overload_index,
                    receiver_constraints,
                    is_paramspec_value,
                })
            })
    }
}

/// Receiver comparisons are evaluated in the inference scope of the call or signature relation.
#[derive(Clone, Debug, get_size2::GetSize, PartialEq, Eq, Hash, salsa::SalsaValue)]
struct ReceiverConstraints<'db> {
    impossible: bool,
    relations: Box<[(Type<'db>, Type<'db>)]>,
}

impl<'db> ReceiverConstraints<'db> {
    fn new(
        impossible: bool,
        relations: impl IntoIterator<Item = (Type<'db>, Type<'db>)>,
    ) -> Option<Self> {
        let constraints = Self {
            impossible,
            // Drop relations that hold even for subtyping. Keep direct type variables because
            // even an upper bound of `object` or a lower bound of `Never` can inform inference.
            relations: relations
                .into_iter()
                .filter(|&(receiver, annotation)| !Self::is_trivial(receiver, annotation, |_| true))
                .collect(),
        };
        (impossible || !constraints.relations.is_empty()).then_some(constraints)
    }

    fn is_trivial(
        receiver: Type<'db>,
        annotation: Type<'db>,
        is_inferable: impl Fn(BoundTypeVarInstance<'db>) -> bool,
    ) -> bool {
        (receiver == Type::Never || annotation == Type::object())
            && !matches!(receiver, Type::TypeVar(var) if is_inferable(var))
            && !matches!(annotation, Type::TypeVar(var) if is_inferable(var))
    }

    fn apply_type_mapping(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        type_mapping: &TypeMapping<'_, 'db>,
        tcx: TypeContext<'db>,
        visitor: &ApplyTypeMappingVisitor<'_, 'db>,
    ) -> Option<Self> {
        let relations = self.relations.iter().map(|&(receiver, annotation)| {
            (
                receiver.apply_type_mapping_impl(db, env, type_mapping, tcx, visitor),
                annotation.apply_type_mapping_impl(db, env, type_mapping, tcx, visitor),
            )
        });
        Self::new(self.impossible, relations)
    }

    fn requires_lazy_evaluation(
        &self,
        db: &'db dyn Db,
        checker: &TypeRelationChecker<'_, '_, 'db>,
    ) -> bool {
        self.types().any(|ty| {
            // Aliases can hide type variables; leave their evaluation to the checker.
            any_over_type(db, checker.env, ty, false, |ty| {
                matches!(ty, Type::TypeVar(_) | Type::TypeAlias(_))
            })
        })
    }

    fn types(&self) -> impl Iterator<Item = Type<'db>> + '_ {
        self.relations
            .iter()
            .flat_map(|&(receiver, annotation)| [receiver, annotation])
    }

    fn when_assignable<'c>(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        constraints: Construction<'_, 'c, 'db>,
        compare: impl Fn(Type<'db>, Type<'db>) -> ConstraintSet<'db, 'c>,
    ) -> ConstraintSet<'db, 'c> {
        if self.impossible {
            return ConstraintSet::never(constraints.builder);
        }
        self.relations
            .iter()
            .when_all(db, constraints, |&(receiver, annotation)| {
                // TODO: Also intersect nested receiver type variables, such as the `T` in
                // `self: list[T]`, with their valid specializations when constructing or solving
                // the receiver constraint set.
                let receiver_typevar = match annotation {
                    Type::TypeVar(typevar) => Some(typevar),
                    Type::TypeAlias(_) => annotation.resolve_type_alias(db).as_typevar(),
                    _ => None,
                };
                if receiver_typevar.is_some_and(|typevar| {
                    Signature::receiver_violates_typevar_domain(db, env, receiver, typevar)
                }) {
                    ConstraintSet::never(constraints.builder)
                } else {
                    compare(receiver, annotation)
                }
            })
    }
}

/// Whether one callable signature's parameters are compatible with another's.
pub(crate) enum ParameterConsistency<'db> {
    /// The parameters are compatible.
    Consistent,
    /// The parameters are incompatible, with context explaining the incompatibility.
    Inconsistent(ErrorContextTree<'db>),
}

/// Whether one callable signature's return type is compatible with another's.
pub(crate) enum ReturnTypeConsistency<'db> {
    /// The return types are compatible.
    Consistent,
    /// The return types are incompatible, with context explaining the incompatibility.
    Inconsistent(ErrorContextTree<'db>),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct SignatureRelationKey<'db> {
    // Signature recursion for recursive protocols keeps revisiting the same method declarations
    // under ever-growing specializations. We key the guard on declaration identity so it can
    // break that active cycle, while synthetic `Callable[...]` signatures still fall through to
    // the ordinary relation logic because they do not carry definitions.
    source_definition: Definition<'db>,
    target_definition: Definition<'db>,
    relation: TypeRelation,
    // Recursive comparisons may introduce fresh copies of the same signature's type variables.
    // The active recursion guard must recognize the declaration pair across those scopes.
    collects_constraints: bool,
}

impl<'db> SignatureRelationKey<'db> {
    fn from_signatures(
        source: &Signature<'db>,
        target: &Signature<'db>,
        relation: TypeRelation,
        typevar_evaluation: TypeVarEvaluation,
    ) -> Option<Self> {
        Some(Self {
            source_definition: source.definition?,
            target_definition: target.definition?,
            relation,
            collects_constraints: typevar_evaluation.is_lazy(),
        })
    }
}

pub(crate) type SignatureRelationVisitor<'db> = ActiveRecursionDetector<SignatureRelationKey<'db>>;

pub(super) fn walk_signature<'db, V: super::visitor::TypeVisitor<'db> + ?Sized>(
    db: &'db dyn Db,
    signature: &Signature<'db>,
    visitor: &V,
) {
    if let Some(generic_context) = &signature.generic_context {
        walk_generic_context(db, *generic_context, visitor);
    }
    for ty in signature.receiver_constraint_types() {
        visitor.visit_type(db, ty);
    }
    for parameter in &signature.parameters {
        visitor.visit_parameter(db, parameter);
    }
    if !signature.is_paramspec_value() {
        visitor.visit_type(db, signature.return_ty);
    }
    // what a call narrows by is part of what the signature says, like its return type: a type
    // parameter named only in `-> x is int else x is not T` is still one of the function's
    for guard in &signature.narrowing_guards {
        for (ty, _) in guard.kind.polarized_types() {
            visitor.visit_type(db, ty);
        }
    }
    // a function's own set is only worked out where a comparison asks for it, so only a
    // callable type's written clause is part of what the signature mentions
    if let SignatureRaises::Clause(raises) = signature.raises {
        visitor.visit_type(db, raises);
    }
}

/// Describes how a `functools.partial(...)` call binds one overload's parameters.
///
/// `call/bind.rs` computes this from argument matching. Signature rewriting then consumes this
/// summary to synthesize the reduced callable that a partial object exposes.
#[derive(Clone, Debug)]
pub(crate) struct PartialApplication<'db> {
    positionally_bound: Box<[bool]>,
    keyword_defaults: Box<[Option<Type<'db>>]>,
    keyword_bound: Box<[bool]>,
}

impl<'db> PartialApplication<'db> {
    /// Creates an empty partial-application summary for a signature with `parameter_count`
    /// parameters.
    pub(crate) fn new(parameter_count: usize) -> Self {
        Self {
            positionally_bound: vec![false; parameter_count].into_boxed_slice(),
            keyword_defaults: vec![None; parameter_count].into_boxed_slice(),
            keyword_bound: vec![false; parameter_count].into_boxed_slice(),
        }
    }

    /// Marks the parameter at `parameter_index` as consumed by a positional binding.
    pub(crate) fn bind_positionally(&mut self, parameter_index: usize) {
        self.positionally_bound[parameter_index] = true;
    }

    /// Marks the parameter at `parameter_index` as bound by keyword and records the synthesized
    /// default type that should appear in the reduced signature, if any.
    pub(crate) fn bind_by_keyword(
        &mut self,
        parameter_index: usize,
        default_ty: Option<Type<'db>>,
    ) {
        self.keyword_bound[parameter_index] = true;
        self.keyword_defaults[parameter_index] = default_ty;
    }

    /// Returns `true` if the parameter at `parameter_index` is removed from the reduced signature
    /// because it was already supplied positionally to `functools.partial(...)`.
    pub(crate) fn is_positionally_bound(&self, parameter_index: usize) -> bool {
        self.positionally_bound[parameter_index]
    }

    fn keyword_default(&self, parameter_index: usize) -> Option<Type<'db>> {
        self.keyword_defaults[parameter_index]
    }

    fn is_keyword_bound(&self, parameter_index: usize) -> bool {
        self.keyword_bound[parameter_index]
    }
}

/// basedpython: what a parameter receives from the parameters of a signature it is accepted in
/// place of; see [`Parameters::counterpart_in`]
enum Counterpart<'a, 'db> {
    /// no argument of that signature reaches it
    Nothing,
    /// the arguments of this one parameter, and of no other
    One(&'a Parameter<'db>),
    /// arguments no one parameter's type describes: of several, or only some of one's
    Mixed,
}

/// bucket parameter kinds for matching an override's parameters to its base's by name, for
/// inherited defaults. positional only and positional-or-keyword share a bucket so that a base
/// declared with PEP-570 `/` matches an override that uses the default kind. the other kinds
/// (keyword-only, variadic, keyword-variadic) are kept separate so we don't inherit, e.g. a
/// regular keyword default onto a `*args` parameter that happens to share its name
fn parameter_kind_tag(kind: &ParameterKind<'_>) -> u8 {
    match kind {
        ParameterKind::PositionalOnly { .. } | ParameterKind::PositionalOrKeyword { .. } => 0,
        ParameterKind::Variadic { .. } => 1,
        ParameterKind::KeywordOnly { .. } => 2,
        ParameterKind::KeywordVariadic { .. } => 3,
    }
}

impl<'db> Signature<'db> {
    pub(crate) fn new(parameters: Parameters<'db>, return_ty: Type<'db>) -> Self {
        Self {
            generic_context: None,
            definition: None,
            extras: None,
            parameters,
            return_ty,
            narrowing_guards: Box::default(),
            deferred_assertions: None,
            raises: SignatureRaises::Unstated,
        }
    }

    pub(crate) fn new_generic(
        generic_context: Option<GenericContext<'db>>,
        parameters: Parameters<'db>,
        return_ty: Type<'db>,
    ) -> Self {
        Self {
            generic_context,
            definition: None,
            extras: None,
            parameters,
            return_ty,
            narrowing_guards: Box::default(),
            deferred_assertions: None,
            raises: SignatureRaises::Unstated,
        }
    }

    /// Registers a generated method's `Self` and connects class-scoped field annotations to it.
    pub(super) fn with_inferable_self(
        mut self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        self_typevar: BoundTypeVarInstance<'db>,
    ) -> Self {
        self.generic_context = Some(GenericContext::from_typevar_instances(
            db,
            env,
            self.generic_context
                .iter()
                .flat_map(|context| context.variables(db))
                .chain(std::iter::once(self_typevar)),
        ));
        self.apply_type_mapping_impl(
            db,
            &TypeMapping::BindSelf(SelfBinding::new(db, env, Type::TypeVar(self_typevar), None)),
            TypeContext::default(),
            &ApplyTypeMappingVisitor::new(env),
        )
    }

    pub(super) fn into_paramspec_value(mut self) -> Self {
        self.return_ty = Type::unknown();
        self = self.without_body_guards();
        if let Some(extras) = self.extras.as_mut() {
            extras.is_paramspec_value = true;
        } else {
            self.extras = SignatureExtras::new(None, None, true);
        }
        self
    }

    /// basedpython: this signature with no `local` / `once` modifier on any parameter, which
    /// is a promise about what the function's body does with the argument
    pub(crate) fn without_parameter_borrows(mut self) -> Self {
        self.parameters = self.parameters.without_borrows();
        self
    }

    /// basedpython: this signature without what it says about the function's body
    ///
    /// a callable typed `Callable[P, R]` takes the parameters from `P` and the return type from
    /// `R`, and says nothing about what the function does beyond that, so a wrapper typed that way
    /// may well swallow an assertion the function makes (`except AssertionError`), or test
    /// something else. a `TypeIs` return comes back through `R`, and narrows the parameter a
    /// `TypeIs` narrows with or without a guard naming it: a recovered one is only written as a
    /// `TypeIs` when it is about that parameter
    pub(crate) fn without_body_guards(mut self) -> Self {
        self.narrowing_guards = Box::default();
        self.deferred_assertions = None;
        self
    }

    fn is_paramspec_value(&self) -> bool {
        self.extras
            .as_ref()
            .is_some_and(|extras| extras.is_paramspec_value)
    }

    /// A captured parameter list refers to typevars owned by the surrounding call inference.
    /// Eager comparisons still use its generic context to simplify bounds for compatibility.
    fn local_generic_context(&self, evaluation: TypeVarEvaluation) -> Option<GenericContext<'db>> {
        self.generic_context
            .filter(|_| !evaluation.is_lazy() || !self.is_paramspec_value())
    }

    /// A dynamically callable value accepts arbitrary arguments and supplies no expected
    /// type for their expressions.
    pub(crate) fn dynamic(return_ty: Type<'db>) -> Self {
        let parameters = Parameters::new(
            [
                Parameter::variadic(Name::new_static("args")),
                Parameter::keyword_variadic(Name::new_static("kwargs")),
            ],
            ParametersKind::Gradual,
        );
        Self::new(parameters, return_ty)
    }

    /// Return a typed signature from a function definition.
    #[expect(clippy::too_many_arguments)]
    pub(super) fn from_function(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        pep695_generic_context: Option<GenericContext<'db>>,
        definition: Definition<'db>,
        function_node: &ast::StmtFunctionDef,
        has_implicitly_positional_first_parameter: bool,
        return_callable_typevar_scope: ReturnCallableTypeVarScope,
        lowered: Option<&LoweredParameters>,
    ) -> Self {
        let file = definition.program_file(db);
        let index = semantic_index(db, file);
        // All annotations in a signature are inferred together, either in the type-parameter
        // scope or in the function's deferred definition. An unannotated signature needs neither.
        let inference = LazyCell::new(|| {
            if function_node.type_params.is_some() {
                let scope =
                    index.node_scope(NodeWithScopeRef::FunctionTypeParameters(function_node));
                Either::Left(infer_complete_scope_types(db, scope.to_scope_id(db, file)))
            } else {
                Either::Right(infer_deferred_types(db, definition))
            }
        });
        let annotation = |expression: &ast::Expr| match *inference {
            Either::Left(types) => (
                types.expression_type(expression),
                types.type_expression_flags(expression),
            ),
            Either::Right(types) => (
                types.expression_type(expression),
                types.type_expression_flags(expression),
            ),
        };
        let parameters = Parameters::from_parameters(
            db,
            &ProgramEnvironment::from_definition(definition),
            index,
            function_node.parameters.as_ref(),
            has_implicitly_positional_first_parameter,
            lowered,
            GradualReading::of(db, file.file(db)),
            &annotation,
        );
        // basedpython: a `.by` function may add keyword-only parameters to a `ParamSpec`, which
        // is how a decorator returning `(**P, k: K) -> R` is implemented
        let parameters = if file.file(db).source_type(db).is_basedpython() {
            parameters.with_recognised_paramspec_suffix(db)
        } else {
            parameters
        };
        let return_ty = if function_node.is_asserts_return {
            // basedpython: `-> asserts x` names a place, not a type. such a function
            // returns `None` — it raises when the assertion doesn't hold
            Type::none(db, env)
        } else {
            function_node
                .returns
                .as_deref()
                .map(|returns| annotation(returns).0)
                .unwrap_or_else(Type::unknown)
        };
        let narrowing_guards =
            NarrowingGuard::from_return_annotation(db, definition, function_node, return_ty);
        let legacy_generic_context = GenericContext::from_function_params(
            db,
            definition,
            &parameters,
            return_ty,
            &narrowing_guards,
        );
        let full_generic_context = GenericContext::merge_pep695_and_legacy(
            db,
            pep695_generic_context,
            legacy_generic_context,
        );

        let return_callable_typevar_scope =
            if lexical_return_callable_typevars(db, definition, function_node) {
                ReturnCallableTypeVarScope::Lexical
            } else {
                return_callable_typevar_scope
            };
        let (generic_context, return_ty) = match return_callable_typevar_scope {
            ReturnCallableTypeVarScope::Lexical => (full_generic_context, return_ty),
            ReturnCallableTypeVarScope::Public => {
                // Look for any typevars bound by this function that are only mentioned in a
                // Callable return type. (We do this after merging the legacy and PEP-695 contexts
                // because we need to apply this heuristic to PEP-695 typevars as well.)
                GenericContext::remove_callable_only_typevars(
                    db,
                    full_generic_context,
                    &parameters,
                    return_ty,
                    definition,
                )
            }
        };

        Self {
            generic_context,
            definition: Some(definition),
            extras: None,
            parameters,
            return_ty,
            narrowing_guards,
            deferred_assertions: None,
            raises: SignatureRaises::Unstated,
        }
    }

    /// basedpython: names the parameter a `TypeIs` / `TypeGuard` return narrows when the
    /// annotation names none: PEP 742's first positional parameter, after `self` / `cls` when
    /// `skips_receiver`
    ///
    /// it is recorded as the guard `-> x is T` would have written, so a bound call, an unbound
    /// call and a comparison with another signature all resolve it by name — once the receiver
    /// is bound away, its position no longer says which parameter it was
    pub(crate) fn name_implicitly_narrowed_parameter(&mut self, skips_receiver: bool) {
        if !self.narrowing_guards.is_empty()
            || !matches!(self.return_ty, Type::TypeIs(_) | Type::TypeGuard(_))
        {
            return;
        }
        let Some(name) = self.implicitly_narrowed_parameter(skips_receiver).cloned() else {
            return;
        };
        self.narrowing_guards = Box::new([NarrowingGuard {
            name,
            members: Box::default(),
            root_is_first_parameter: !skips_receiver,
            kind: NarrowingGuardKind::Predicate,
        }]);
    }

    /// The parameter a `TypeIs` / `TypeGuard` return narrows when nothing names one: the first
    /// positional parameter, or the one after the receiver when `skips_receiver`
    pub(crate) fn implicitly_narrowed_parameter(&self, skips_receiver: bool) -> Option<&Name> {
        self.parameters
            .positional()
            .nth(usize::from(skips_receiver))
            .and_then(Parameter::name)
    }

    /// basedpython: what a call narrows through this signature's `TypeIs` / `TypeGuard`
    /// return, or `None` for any other return. a guard names it; without one, a call narrows
    /// whatever it passes first, as the call site resolves it
    fn narrowed_argument(&self) -> Option<NarrowedArgument<'_>> {
        if !matches!(self.return_ty, Type::TypeIs(_) | Type::TypeGuard(_)) {
            return None;
        }
        let Some(guard) = self.narrowing_guards.first() else {
            return Some(match self.parameters.iter().next() {
                Some(parameter) => NarrowedArgument::of_parameter(0, parameter, &[]),
                None => NarrowedArgument::Nothing,
            });
        };
        Some(self.guarded_argument(guard))
    }

    /// basedpython: the `T` of a `TypeIs[T]` this signature returns about a place other than its
    /// first argument, which only a written `-> b is int` names.
    ///
    /// such a function is a `bool` that narrows that place, as a recovered predicate about it is
    fn place_type_is(&self, db: &'db dyn Db) -> Option<(&NarrowingGuard<'db>, Type<'db>)> {
        let Type::TypeIs(type_is) = self.return_ty else {
            return None;
        };
        if type_is.place_info(db).is_some() {
            return None;
        }
        let guard = self
            .narrowing_guards
            .iter()
            .find(|guard| matches!(guard.kind, NarrowingGuardKind::Predicate))?;
        let about_first_argument = matches!(
            self.guarded_argument(guard),
            NarrowedArgument::Parameter {
                position: Some(0),
                members: [],
                ..
            }
        );
        (!about_first_argument).then(|| (guard, type_is.type_argument(db)))
    }

    /// basedpython: what a call through this signature reaches with `guard`, which names a
    /// parameter of it, the receiver it was bound to, or a place in the calling scope
    fn guarded_argument<'a>(&'a self, guard: &'a NarrowingGuard<'db>) -> NarrowedArgument<'a> {
        match self
            .parameters
            .iter()
            .enumerate()
            .find(|(_, parameter)| parameter.name() == Some(&guard.name))
        {
            Some((index, parameter)) => {
                NarrowedArgument::of_parameter(index, parameter, &guard.members)
            }
            None if guard.root_is_first_parameter => NarrowedArgument::Receiver {
                members: &guard.members,
            },
            None => NarrowedArgument::Place {
                name: &guard.name,
                members: &guard.members,
            },
        }
    }

    /// Returns the binding referenced by a direct `P.args` or `P.kwargs` variadic parameter.
    ///
    /// Returns `None` if this signature has no `ParamSpec` component parameters, or if none of
    /// their `ParamSpec`s has the same identity as `typevar`.
    ///
    /// This also exposes captured bindings that are intentionally absent from the function's own
    /// generic context.
    pub(super) fn paramspec_component_binding(
        &self,
        db: &'db dyn Db,
        typevar: TypeVarInstance<'db>,
    ) -> Option<BoundTypeVarInstance<'db>> {
        self.parameters
            .paramspec_component_bindings(db)
            .find(|bound| bound.typevar(db).identity(db) == typevar.identity(db))
    }

    /// Returns the signature which accepts any parameters and returns an `Unknown` type.
    pub(crate) fn unknown() -> Self {
        Self::new(Parameters::unknown(), Type::unknown())
    }

    /// Return the "bottom" signature, subtype of all other fully-static signatures.
    pub(crate) fn bottom() -> Self {
        Self::new(Parameters::bottom(), Type::Never)
    }

    /// Returns whether this is the bottom signature, which is assignable to all other signatures.
    /// (It accepts all parameter lists, and returns `Never`.)
    fn is_bottom(&self) -> bool {
        self.return_ty.is_never()
            && self.parameters.is_bottom()
            && self.receiver_constraints().is_none()
    }

    /// Returns whether this is the top signature, which is assignable from all other signatures.
    /// (It permits no calls, and has return type `object`.)
    fn is_top(&self) -> bool {
        self.return_ty.is_object()
            && self.parameters.is_fully_top()
            && self.receiver_constraints().is_none()
    }

    /// Returns `true` if `Self` should be hidden from the generic context display.
    ///
    /// `Self` is hidden if it does not appear in:
    /// 1. The return type
    /// 2. Any explicitly annotated parameter (not inferred)
    pub(crate) fn should_hide_self_from_display(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> bool {
        !self.return_ty.contains_self(db, env)
            && !self.parameters().iter().any(|p| {
                p.should_annotation_be_displayed() && p.annotated_type().contains_self(db, env)
            })
    }

    fn with_inherited_generic_context(
        mut self,
        db: &'db dyn Db,
        inherited_generic_context: GenericContext<'db>,
    ) -> Self {
        match self.generic_context.as_mut() {
            Some(generic_context) => {
                *generic_context = generic_context.merge(db, inherited_generic_context);
            }
            None => {
                self.generic_context = Some(inherited_generic_context);
            }
        }
        self
    }

    fn cycle_normalized(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        previous: &Self,
        cycle: &salsa::Cycle,
    ) -> Self {
        let return_ty = self
            .return_ty
            .cycle_normalized(db, env, previous.return_ty, cycle);

        let parameters = if self.parameters.len() == previous.parameters.len() {
            Parameters::new(
                self.parameters
                    .iter()
                    .zip(previous.parameters.iter())
                    .map(|(curr, prev)| curr.cycle_normalized(db, env, prev, cycle))
                    .collect::<Box<[_]>>(),
                self.parameters.kind(),
            )
        } else {
            debug_assert_eq!(previous.parameters, Parameters::bottom());
            self.parameters.clone()
        };

        Self {
            generic_context: self.generic_context,
            definition: self.definition,
            extras: self.extras.clone(),
            parameters,
            return_ty,
            narrowing_guards: self.narrowing_guards.clone(),
            deferred_assertions: self.deferred_assertions,
            raises: self.raises,
        }
    }

    fn recursive_type_normalized_impl(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        div: Type<'db>,
        nested: bool,
    ) -> Option<Self> {
        let return_ty = if nested {
            self.return_ty
                .recursive_type_normalized_impl(db, env, div, true)?
        } else {
            self.return_ty
                .recursive_type_normalized_impl(db, env, div, true)
                .unwrap_or(div)
        };
        let parameters = {
            let mut parameters = Vec::with_capacity(self.parameters.len());
            for param in &self.parameters {
                parameters.push(param.recursive_type_normalized_impl(db, env, div, nested)?);
            }
            Parameters::new(parameters, self.parameters.kind())
        };
        Some(Self {
            generic_context: self.generic_context,
            definition: self.definition,
            extras: self.extras.clone(),
            parameters,
            return_ty,
            narrowing_guards: self.narrowing_guards.clone(),
            deferred_assertions: self.deferred_assertions,
            raises: self.raises,
        })
    }

    pub(super) fn apply_type_mapping_impl<'a>(
        &self,
        db: &'db dyn Db,
        type_mapping: &TypeMapping<'a, 'db>,
        tcx: TypeContext<'db>,
        visitor: &ApplyTypeMappingVisitor<'_, 'db>,
    ) -> Self {
        let env = visitor.env;
        Self {
            generic_context: self.generic_context.and_then(|context| {
                type_mapping.update_signature_generic_context(db, context, visitor)
            }),
            definition: self.definition,
            extras: SignatureExtras::new(
                self.source_overload_index_raw(),
                self.map_receiver_constraints(db, env, type_mapping, tcx, visitor),
                self.is_paramspec_value(),
            ),
            parameters: self.parameters.apply_type_mapping_impl(
                db,
                env,
                type_mapping,
                tcx,
                visitor,
            ),
            return_ty: if self.is_paramspec_value() {
                self.return_ty
            } else {
                self.return_ty
                    .apply_type_mapping_impl(db, env, type_mapping, tcx, visitor)
            },
            narrowing_guards: self
                .narrowing_guards
                .iter()
                .map(|guard| NarrowingGuard {
                    kind: guard
                        .kind
                        .apply_type_mapping_impl(db, env, type_mapping, tcx, visitor),
                    ..guard.clone()
                })
                .collect(),
            deferred_assertions: self.deferred_assertions,
            raises: self
                .raises
                .apply_type_mapping_impl(db, env, type_mapping, tcx, visitor),
        }
    }

    pub(crate) fn freshen_bound_typevars(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        delta: u32,
    ) -> Self {
        let Some(context) = self.generic_context else {
            return self.clone();
        };
        self.freshen_context(db, env, context, TypeVarFreshening::Offset(delta))
    }

    fn freshen_context(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        generic_context: GenericContext<'db>,
        freshening: TypeVarFreshening<'db>,
    ) -> Self {
        self.apply_type_mapping_impl(
            db,
            &TypeMapping::FreshenBoundTypeVars {
                generic_context,
                freshening,
            },
            TypeContext::default(),
            &ApplyTypeMappingVisitor::new(env),
        )
    }

    /// Keep incoming class arguments separate from this method's own type parameters.
    fn freshen_for_owner_specialization(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        specialization: Specialization<'db>,
    ) -> Self {
        let Some(generic_context) = self.generic_context else {
            return self.clone();
        };
        let arguments = specialization
            .generic_context(db)
            .variables(db)
            .zip(specialization.types(db))
            .filter_map(|(parameter, &argument)| {
                (argument
                    .as_typevar()
                    .is_none_or(|var| !var.is_same_typevar_as(db, parameter)))
                .then_some(argument)
            });
        if let Some(delta) = freshening_delta(db, arguments, generic_context) {
            // Accessing `Box[T]` inside `Box.method[T]` must keep the class argument separate
            // from the projected method's local T. Rename the method's binders before
            // substituting the class arguments, while those occurrences are distinguishable.
            self.freshen_bound_typevars(db, env, delta)
        } else {
            // Identity substitutions introduce no new occurrences. A different nonce already
            // distinguishes two occurrences; freshening just because they share a declaration
            // would introduce unbounded new identities during recursive member projection.
            self.clone()
        }
    }

    fn types_for_freshening(&self, db: &'db dyn Db) -> impl Iterator<Item = Type<'db>> {
        let typevars = self
            .generic_context
            .into_iter()
            .flat_map(|context| context.variables(db))
            .map(Type::TypeVar);
        let parameters = self.parameters.iter().flat_map(|parameter| {
            std::iter::once(parameter.annotated_type()).chain(parameter.eager_default_type())
        });
        typevars
            .chain(self.receiver_constraint_types())
            .chain(parameters)
            .chain(std::iter::once(self.return_ty))
    }

    pub(crate) fn find_legacy_typevars_impl(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        binding_context: Option<Definition<'db>>,
        typevars: &mut FxOrderSet<BoundTypeVarInstance<'db>>,
        visitor: &FindLegacyTypeVarsVisitor<'db>,
    ) {
        for ty in self.receiver_constraint_types() {
            ty.find_legacy_typevars_impl(db, env, binding_context, typevars, visitor);
        }
        for param in &self.parameters {
            param.annotated_type().find_legacy_typevars_impl(
                db,
                env,
                binding_context,
                typevars,
                visitor,
            );
            if let Some(ty) = param.eager_default_type() {
                ty.find_legacy_typevars_impl(db, env, binding_context, typevars, visitor);
            }
        }
        self.return_ty
            .find_legacy_typevars_impl(db, env, binding_context, typevars, visitor);
    }

    /// Return the parameters in this signature.
    pub(crate) fn parameters(&self) -> &Parameters<'db> {
        &self.parameters
    }

    fn single_required_positional_parameter_type(&self) -> Option<Type<'db>> {
        match self.parameters.as_slice() {
            [parameter] if parameter.is_positional() && !parameter.has_default() => {
                Some(parameter.annotated_type())
            }
            _ => None,
        }
    }

    /// Aggregation checks only parameter and return types. A receiver check must hold
    /// unconditionally and contribute no inference bounds. A `ParamSpec` value has no
    /// meaningful return type.
    fn supports_overload_aggregation(&self, db: &'db dyn Db, inferable: TypeVarSet<'db>) -> bool {
        !self.is_paramspec_value()
            && self.receiver_constraints().is_none_or(|constraints| {
                !constraints.impossible
                    && constraints.relations.iter().all(|&(receiver, annotation)| {
                        ReceiverConstraints::is_trivial(receiver, annotation, |var| {
                            var.is_inferable(db, inferable)
                                || var.is_inferable(db, self.inferable_typevars(db))
                        })
                    })
            })
    }

    /// Restrict the base signature to positional calls for parameters whose keyword name
    /// is lost in every overriding overload. This comparison-only signature may contain
    /// a positional-only parameter after a positional-or-keyword parameter so that we
    /// can still check keyword calls for the names that the override retains.
    pub(super) fn with_relaxed_override_keywords(
        &self,
        overriding: &CallableSignature<'db>,
    ) -> Self {
        let mut adapted = self.clone();
        for (index, parameter) in self.parameters.positional().enumerate() {
            let ParameterKind::PositionalOrKeyword { name, default_type } = parameter.kind() else {
                continue;
            };
            if overriding.iter().all(|signature| {
                let parameters = signature.parameters();
                parameters.get_positional(index).is_some_and(|positional| {
                    // Keep the keyword requirement if it can bind to a named parameter or
                    // to **kwargs without also needing a positional argument in its slot.
                    // In that case normal assignability must still check the keyword's type.
                    parameters.keyword_by_name(name).is_none()
                        && !(parameters.keyword_variadic().is_some() && positional.has_default())
                        && positional.keyword_name().is_none_or(|keyword| {
                            self.parameters.keyword_by_name(keyword).is_none()
                                && self.parameters.keyword_variadic().is_none()
                        })
                })
            }) {
                Arc::make_mut(&mut adapted.parameters.data).value[index].kind =
                    ParameterKind::PositionalOnly {
                        name: Some(name.clone()),
                        default_type: *default_type,
                    };
                // Recursive comparisons of the declarations must use their original signatures.
                adapted.definition = None;
            }
        }
        adapted
    }

    pub(super) fn with_nominal_protocol_receiver(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        origin: ClassLiteral<'db>,
        self_type: Type<'db>,
    ) -> Option<Self> {
        let receiver = self
            .parameters
            .explicit_positional_receiver_annotation()?
            .resolve_type_alias(db);
        let protocol = receiver.as_protocol_instance()?;
        if protocol.materialization_kind(db).is_some()
            || protocol.class_origin(db)?.class_literal(db) != origin
        {
            return None;
        }
        // The receiver is implicit at call sites, so its name and default do not participate
        // in signature compatibility.
        let receiver = Parameter::positional_only(None)
            .with_annotated_type(Type::NominalInstance(protocol.nominal_origin_instance(db)?));
        let parameters = self.parameters.with_transformed_parameters(
            std::iter::once(receiver).chain(self.parameters.iter().skip(1).cloned()),
        );
        Some(
            self.clone()
                .with_parameters(parameters)
                .apply_type_mapping_impl(
                    db,
                    &TypeMapping::BindSelf(SelfBinding::new(
                        db,
                        env,
                        self_type,
                        self.definition.map(BindingContext::Definition),
                    )),
                    TypeContext::default(),
                    &ApplyTypeMappingVisitor::new(env),
                ),
        )
    }

    /// Adds an implicit annotation to the first parameter of this signature, if that parameter is
    /// positional and does not already have an annotation. We do not check whether that's the
    /// right thing to do! The caller must determine whether the first parameter is actually a
    /// `self` or `cls` parameter, and must determine the correct type to use as the implicit
    /// annotation.
    pub(crate) fn add_implicit_self_annotation(
        &mut self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        self_type: impl FnOnce() -> Option<Type<'db>>,
    ) {
        if let Some(first_parameter) = self.parameters.data.value.first()
            && first_parameter.is_positional()
            && first_parameter.annotated_type.is_unknown()
            && first_parameter.inferred_annotation
            && let Some(self_type) = self_type()
            && let Some(first_parameter) =
                Arc::make_mut(&mut self.parameters.data).value.first_mut()
        {
            first_parameter.annotated_type = self_type;

            // If we've added an implicit `self` annotation, we might need to update the
            // signature's generic context, too. (The generic context should include any synthetic
            // typevars created for `typing.Self`, even if the `typing.Self` annotation was added
            // implicitly.)
            let self_typevar = match self_type {
                Type::TypeVar(self_typevar) => Some(self_typevar),
                Type::SubclassOf(subclass_of) => subclass_of.into_type_var(),
                _ => None,
            };

            if let Some(self_typevar) = self_typevar {
                match self.generic_context.as_mut() {
                    Some(generic_context)
                        if generic_context
                            .binds_typevar(db, self_typevar.typevar(db))
                            .is_some() => {}
                    Some(generic_context) => {
                        *generic_context = GenericContext::from_typevar_instances(
                            db,
                            env,
                            std::iter::once(self_typevar).chain(generic_context.variables(db)),
                        );
                    }
                    None => {
                        self.generic_context = Some(GenericContext::from_typevar_instances(
                            db,
                            env,
                            std::iter::once(self_typevar),
                        ));
                    }
                }
            }
        }
    }

    /// basedpython: whether [`Signature::inherit_unannotated_parameters`] could still fill
    /// anything in — that is, whether some parameter is awaiting an inferred annotation
    ///
    /// used to avoid an MRO walk for the common case of a fully annotated method
    pub(crate) fn has_inherited_annotations_to_fill(&self) -> bool {
        self.parameters
            .iter()
            .any(|param| param.inferred_annotation && param.annotated_type.is_unknown())
    }

    /// basedpython: give the parameter `name` the type `ty` as though it had been written, when
    /// the source left it unannotated. every source consulted after this one sees it as declared
    pub(crate) fn declare_unannotated_parameter(&mut self, name: &Name, ty: Type<'db>) {
        for parameter in &mut Arc::make_mut(&mut self.parameters.data).value {
            if parameter.inferred_annotation
                && parameter.annotated_type.is_unknown()
                && parameter.name() == Some(name)
            {
                parameter.annotated_type = ty;
                parameter.inferred_annotation = false;
            }
        }
    }

    /// basedpython: fill in every parameter the source left unannotated from `sources`, the
    /// signatures whose calls this function accepts in their place: the overloads of the methods
    /// it overrides, or the overloads it implements. so
    /// ```by
    /// class A:
    ///     def f(self, a: int): ...
    ///
    /// class B(A):
    ///     override def f(self, a): ...
    ///
    /// def g(x: int) -> int
    /// def g(x: str) -> str
    /// def g(x): ...
    /// ```
    /// type `a` as `int`, and `x` as `int | str`
    ///
    /// a parameter receives the arguments of its counterpart in each source — see
    /// [`Parameters::counterpart_in`] — so it takes the union of their types. a source that hands
    /// it nothing has no say
    ///
    /// but when what a source hands it cannot be stated here, the parameter is left as it was,
    /// since a type made of the others would reject arguments that source accepts. that is
    /// arguments of more than one of the source's parameters, a counterpart left gradual itself,
    /// a `*args` or `**kwargs` whose annotation is not the type of each argument, and a counterpart
    /// whose type mentions a type variable `is_visible` does not admit: the overridden method's
    /// own type parameters and its implicit `Self` are bound to that method, and copying one across
    /// would silently rebind it to this function
    ///
    /// `binds_receiver`, and the flag paired with each source, say whether the first parameter of
    /// this signature and of that source is bound by the receiver, and so receives no argument
    pub(crate) fn inherit_unannotated_parameters(
        &mut self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        sources: &[(Signature<'db>, bool)],
        binds_receiver: bool,
        is_visible: impl Fn(BindingContext<'db>) -> bool,
    ) {
        let statable = |ty: Type<'db>| {
            !any_over_type(
                db,
                env,
                ty,
                false,
                |ty| matches!(ty, Type::TypeVar(typevar) if !is_visible(typevar.binding_context(db))),
            )
        };
        let inherited: Vec<(usize, Type<'db>)> = self
            .parameters
            .iter()
            .enumerate()
            .filter(|(_, parameter)| {
                // an explicit annotation, or a type some earlier source already filled in
                parameter.inferred_annotation && parameter.annotated_type.is_unknown()
            })
            .filter_map(|(index, _)| {
                let mut types = Vec::new();
                for (source, source_binds_receiver) in sources {
                    let counterpart = match self.parameters.counterpart_in(
                        index,
                        binds_receiver,
                        &source.parameters,
                        *source_binds_receiver,
                    ) {
                        Counterpart::Nothing => continue,
                        Counterpart::One(counterpart) => counterpart,
                        Counterpart::Mixed => return None,
                    };
                    if counterpart.inferred_annotation
                        || !counterpart.annotates_each_argument(db)
                        || !statable(counterpart.annotated_type)
                    {
                        return None;
                    }
                    types.push(counterpart.annotated_type);
                }
                (!types.is_empty()).then(|| (index, UnionType::from_elements(db, env, types)))
            })
            .collect();

        let parameters = &mut Arc::make_mut(&mut self.parameters.data).value;
        for (index, ty) in inherited {
            if let Some(parameter) = parameters.get_mut(index) {
                parameter.annotated_type = ty;
                parameter.inferred_annotation = false;
            }
        }
    }

    /// basedpython: make this signature generic over every type variable bound to `definition`
    /// that its parameters, or `also`, name and its generic context does not yet hold: one it took
    /// from somewhere else, which binds it to this function the way an annotation written here
    /// would have
    pub(crate) fn bind_type_variables_of(
        &mut self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        definition: Definition<'db>,
        also: Option<Type<'db>>,
    ) {
        let binder = BindingContext::Definition(definition);
        let found: std::cell::RefCell<Vec<BoundTypeVarInstance<'db>>> =
            std::cell::RefCell::new(Vec::new());
        let collect = |ty: Type<'db>| {
            any_over_type(db, env, ty, false, |ty| {
                if let Type::TypeVar(typevar) = ty
                    && typevar.binding_context(db) == binder
                {
                    found.borrow_mut().push(typevar);
                }
                false
            });
        };
        for parameter in &self.parameters {
            collect(parameter.annotated_type);
        }
        if let Some(also) = also {
            collect(also);
        }
        let found = found.into_inner();
        let held = |typevar: BoundTypeVarInstance<'db>| {
            self.generic_context.is_some_and(|context| {
                context
                    .variables(db)
                    .any(|variable| variable.is_same_occurrence(db, typevar))
            })
        };
        let mut added: Vec<BoundTypeVarInstance<'db>> = Vec::new();
        for typevar in found {
            if !held(typevar)
                && !added
                    .iter()
                    .any(|seen| seen.is_same_occurrence(db, typevar))
            {
                added.push(typevar);
            }
        }
        if added.is_empty() {
            return;
        }
        let existing = self
            .generic_context
            .into_iter()
            .flat_map(|context| context.variables(db));
        self.generic_context = Some(GenericContext::from_typevar_instances(
            db,
            env,
            existing.chain(added),
        ));
    }

    /// basedpython: every parameter annotation of this signature read through `map`, which answers
    /// what the annotation means somewhere else, or `None` where it means nothing there. a
    /// parameter `map` has no answer for reads as though it were not annotated, which is what it
    /// says in that other place: see `stub_implementation`
    pub(crate) fn map_parameter_annotations(
        &mut self,
        mut map: impl FnMut(Type<'db>) -> Option<Type<'db>>,
    ) {
        for parameter in &mut Arc::make_mut(&mut self.parameters.data).value {
            if parameter.inferred_annotation {
                continue;
            }
            match map(parameter.annotated_type) {
                Some(mapped) => parameter.annotated_type = mapped,
                None => {
                    parameter.annotated_type = Type::unknown();
                    parameter.inferred_annotation = true;
                }
            }
        }
    }

    /// basedpython: whether [`Signature::inherit_defaults_from`] could still fill anything in —
    /// that is, whether some parameter that a call may leave out is without a default.
    ///
    /// Used to avoid an MRO walk for a method whose parameters are all either required of the
    /// base too or already defaulted here. `binds_receiver` says the first parameter is bound by
    /// the receiver rather than supplied as an argument, so no call ever leaves it out.
    pub(crate) fn has_inheritable_defaults_to_fill(&self, binds_receiver: bool) -> bool {
        self.parameters
            .iter()
            .skip(usize::from(binds_receiver))
            .any(|parameter| {
                !parameter.is_variadic()
                    && !parameter.is_keyword_variadic()
                    && !parameter.has_default()
            })
    }

    /// basedpython: give every parameter the override leaves without a default the one the
    /// overridden method declares for it, so that
    /// ```by
    /// class A:
    ///     def f(self, a=1): ...
    ///
    /// class B(A):
    ///     def f(self, a):
    ///         print(a)
    /// ```
    /// is still callable as `B().f()`.
    ///
    /// Parameters correspond by name and kind bucket, the same way an inherited annotation
    /// matches them: a parameter the override renamed or moved between buckets is not the same
    /// parameter, and is an invalid override to begin with.
    ///
    /// Only a default that [`Type::display_default_value`] can write is inherited, because
    /// carrying it to the call site means writing it into the override's own signature.
    pub(crate) fn inherit_defaults_from(
        &mut self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        base: &Signature<'db>,
    ) {
        for parameter in &mut Arc::make_mut(&mut self.parameters.data).value {
            if parameter.has_default() || parameter.is_variadic() || parameter.is_keyword_variadic()
            {
                continue;
            }
            let Some(name) = parameter.name() else {
                continue;
            };
            let kind = parameter_kind_tag(&parameter.kind);
            let Some(inherited) = base
                .parameters
                .iter()
                .find(|candidate| {
                    candidate.name() == Some(name) && parameter_kind_tag(&candidate.kind) == kind
                })
                .and_then(|candidate| candidate.default_type(db))
            else {
                continue;
            };
            if inherited.display_default_value(db, env).is_none() {
                continue;
            }
            // the base wrote the default against its own annotation, so whether it initialises a
            // type variable is a question about the override's, `def f[T](self, a: T)`. one that
            // fits no specialization of the override's is reported where the override is written
            let fit = parameter.definition.map(|definition| {
                let declared = parameter.annotated_type.erase_overlapping(db, env);
                relate_default(db, env, definition, declared, inherited)
            });
            parameter.set_default_type(match fit {
                Some(DefaultFit::Initialises(inherited)) => {
                    ParameterDefault::Initialising(inherited)
                }
                _ => ParameterDefault::Inferred(inherited),
            });
        }
    }

    /// basedpython: fill in every parameter still without a type of its own from `expected` — the
    /// callable that something declares the function itself to be.
    ///
    /// Positional parameters correspond by position and keyword-only parameters by name, the same
    /// way a call binds arguments to them. A `*args` or `**kwargs` stands for a run of arguments
    /// rather than one, so nothing corresponds to it and it keeps whatever type it had.
    ///
    /// Nothing is inherited from a parameter list that describes a run of arguments rather than a
    /// parameter per position — `Callable[..., T]`, a `ParamSpec`, a `Concatenate` — since there is
    /// nothing to line up against. A type variable is bound to the scope that declared it, so
    /// copying one here would silently rebind it, and those parameters are left alone too.
    pub(crate) fn inherit_unannotated_from_callable(
        &mut self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        expected: &Signature<'db>,
    ) {
        if !expected.parameters().is_standard() {
            return;
        }

        let mut expected_positional = expected
            .parameters()
            .iter()
            .take_while(|parameter| parameter.is_positional());

        for parameter in &mut Arc::make_mut(&mut self.parameters.data).value {
            // advance the positional correspondence even for a parameter that is not going to be
            // filled in, so that the parameters after it still line up
            let corresponding = if parameter.is_positional() {
                expected_positional.next()
            } else if parameter.is_keyword_only() {
                expected.parameters().iter().find(|candidate| {
                    candidate.is_keyword_only() && candidate.name() == parameter.name()
                })
            } else {
                None
            };

            // skip explicit annotations, and any parameter that already has a resolved type
            // (e.g. `self`/`cls` after `add_implicit_self_annotation`)
            if !parameter.inferred_annotation || !parameter.annotated_type.is_unknown() {
                continue;
            }
            let Some(corresponding) = corresponding else {
                continue;
            };
            if corresponding.inferred_annotation {
                continue;
            }
            let inherited = corresponding.annotated_type;
            // a gradual type says no more about the parameter than leaving it unannotated already
            // did, and taking it would displace what a later source — the anonymous hole — has to
            // say: `Callable[[Any], Any]` is how a callback that cannot be spelled out is written
            if inherited.is_dynamic()
                || inherited.has_typevar(db, env)
                || inherited.has_unspecialized_type_var(db, env)
            {
                continue;
            }
            parameter.annotated_type = inherited;
            parameter.inferred_annotation = false;
        }
    }

    /// basedpython: under `sound-types`, open an anonymous type parameter for every parameter
    /// still without a type of its own.
    ///
    /// Runs after every other source of a parameter type — an explicit annotation, the implicit
    /// `self`, a sibling overload, an overridden base method — so it only ever fills what nothing
    /// else could. A `*args` or `**kwargs` stands for a run of arguments rather than one, so a
    /// single hole cannot name it and it is left gradual.
    ///
    /// `binds_receiver` says the first parameter is bound by the receiver rather than supplied
    /// as an argument, so nothing a call site writes lands there and it is not a hole either.
    ///
    /// See [`inferred_parameter_type`].
    pub(crate) fn open_unannotated_parameter_holes(
        &mut self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        function: Definition<'db>,
        binds_receiver: bool,
    ) {
        let mut holes = Vec::new();
        for (index, parameter) in Arc::make_mut(&mut self.parameters.data)
            .value
            .iter_mut()
            .enumerate()
        {
            if !parameter.inferred_annotation
                || !parameter.annotated_type.is_unknown()
                || parameter.is_variadic()
                || parameter.is_keyword_variadic()
                || (binds_receiver && index == 0)
            {
                continue;
            }
            let (Some(name), Some(definition)) = (parameter.name(), parameter.definition) else {
                continue;
            };
            let hole = inferred_parameter_type(db, name, definition, function);
            if let Type::TypeVar(bound_typevar) = hole {
                holes.push(bound_typevar);
            }
            parameter.annotated_type = hole;
            parameter.inferred_annotation = false;
        }

        if holes.is_empty() {
            return;
        }
        self.generic_context = Some(match self.generic_context {
            Some(generic_context) => GenericContext::from_typevar_instances(
                db,
                env,
                generic_context.variables(db).chain(holes),
            ),
            None => GenericContext::from_typevar_instances(db, env, holes),
        });
    }

    /// Return the definition associated with this signature, if any.
    pub(crate) fn definition(&self) -> Option<Definition<'db>> {
        self.definition
    }

    /// basedpython: every place a call to this narrows: [`Self::narrowing_guards`], followed by
    /// the assertions [`Self::deferred_assertions`] names.
    pub(crate) fn all_narrowing_guards(&self, db: &'db dyn Db) -> Cow<'_, [NarrowingGuard<'db>]> {
        let deferred: &[NarrowingGuard<'db>] = match self.deferred_assertions {
            Some(deferred) => deferred_assertion_guards(db, deferred.function, deferred.from_body),
            None => &[],
        };
        if deferred.is_empty() {
            Cow::Borrowed(&self.narrowing_guards)
        } else {
            Cow::Owned(
                self.narrowing_guards
                    .iter()
                    .chain(deferred)
                    .cloned()
                    .collect(),
            )
        }
    }

    /// basedpython: whether a call to this makes an assertion someone wrote down: its own
    /// `-> asserts`, or one it takes on from a method it overrides.
    ///
    /// A recovered assertion is never a written one, so the deferred assertions are only
    /// resolved when some method this one overrides writes an `asserts` of its own.
    pub(crate) fn carries_written_assertion(&self, db: &'db dyn Db) -> bool {
        if self
            .narrowing_guards
            .iter()
            .any(NarrowingGuard::is_written_assertion)
        {
            return true;
        }
        self.deferred_assertions.is_some_and(|deferred| {
            deferred.function.overrides_a_written_assertion(db)
                && self
                    .all_narrowing_guards(db)
                    .iter()
                    .any(NarrowingGuard::is_written_assertion)
        })
    }

    /// basedpython: this signature with every guard it carries in [`Self::narrowing_guards`],
    /// for comparing signatures by what they say rather than by whose they are.
    fn with_resolved_narrowing_guards(mut self, db: &'db dyn Db) -> Self {
        if self.deferred_assertions.is_some() {
            self.narrowing_guards = self
                .all_narrowing_guards(db)
                .into_owned()
                .into_boxed_slice();
            self.deferred_assertions = None;
        }
        self
    }

    pub(crate) fn bind_self(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        self_type: Option<Type<'db>>,
    ) -> Self {
        self.bind_self_with_receiver(db, env, self_type, self_type)
    }

    /// Binds the receiver while preserving the relation between its runtime type and annotation.
    ///
    /// `typing_self_type` is used separately to replace `typing.Self`; it differs from
    /// `receiver_type` for class methods.
    pub(crate) fn bind_self_with_receiver(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        receiver_type: Option<Type<'db>>,
        typing_self_type: Option<Type<'db>>,
    ) -> Self {
        // A fixed unpacked tuple has a known first positional argument, even though it is
        // declared with `*args`. Expand it before consuming the receiver.
        let binding_parameters = if self.parameters.get(0).is_some_and(|parameter| {
            parameter.is_variadic()
                && parameter.has_starred_annotation()
                && parameter
                    .annotated_type()
                    .exact_tuple_instance_spec(db)
                    .is_some_and(|tuple| matches!(tuple.as_ref(), Tuple::Fixed(_)))
        }) {
            self.parameters.expand_starred_variadic_annotations(db)
        } else {
            self.parameters.clone()
        };
        let first_parameter = binding_parameters.get(0);
        let removed_receiver = first_parameter.is_some_and(Parameter::is_positional);
        let explicit_receiver = binding_parameters
            .explicit_positional_receiver_annotation()
            .or_else(|| {
                let parameter = first_parameter?;
                (parameter.is_variadic()
                    && !parameter.has_starred_annotation()
                    && !parameter.inferred_annotation)
                    .then_some(parameter.annotated_type())
            });
        // If no parameter can receive the implicit positional argument, keep the signature
        // for bound-method diagnostics but make it incompatible with callable contracts.
        let impossible_receiver = binding_parameters.is_standard()
            && !removed_receiver
            && !first_parameter.is_some_and(Parameter::is_variadic);

        // TODO: Binding a receiver through a variable-length unpacked tuple needs to account for
        // its possible positional prefixes and suffixes.
        let mut parameters = if removed_receiver {
            binding_parameters.without_first()
        } else {
            binding_parameters.clone()
        };
        let mut return_ty = self.return_ty;
        let binding_context = self.definition.map(BindingContext::Definition);
        let self_mapping = |self_type| {
            // In `P[Self].method`, the owner argument and the method's own `Self` can have
            // the same declaration. Only the occurrence bound by this signature is the receiver.
            if let Some(context) = self.generic_context
                && let Some(typevar) = context.variables(db).find(|typevar| {
                    Some(typevar.binding_context(db)) == binding_context
                        && typevar.typevar(db).is_self(db)
                })
            {
                TypeMapping::ApplySpecialization(ApplySpecialization::Single(
                    typevar,
                    self_type,
                    AliasPolicy::Expand,
                ))
            } else {
                TypeMapping::BindSelf(SelfBinding::new(db, env, self_type, binding_context))
            }
        };
        let receiver_constraint = ReceiverConstraints::new(
            impossible_receiver,
            explicit_receiver.map(|annotation| {
                let receiver = receiver_type.unwrap_or_else(|| {
                    Type::TypeVar(BoundTypeVarInstance::synthetic_self(
                        db,
                        SelfTypeVarOrigin::ReceiverPlaceholder,
                        Type::object(),
                        BindingContext::Synthetic(env.program(db)),
                    ))
                });
                let annotation = if let Some(typing_self_type) = typing_self_type {
                    let mapping = self_mapping(typing_self_type);
                    annotation.apply_type_mapping(db, env, &mapping, TypeContext::default())
                } else {
                    annotation
                };
                (receiver, annotation)
            }),
        );
        let receiver_constraints =
            merge_receiver_constraints(self.receiver_constraints(), receiver_constraint.as_ref());
        if let Some(self_type) = typing_self_type
            && self.needs_self_mapping(db, env, parameters.as_slice())
        {
            let self_mapping = self_mapping(self_type);
            parameters = parameters.apply_type_mapping_impl(
                db,
                env,
                &self_mapping,
                TypeContext::default(),
                &ApplyTypeMappingVisitor::new(env),
            );
            return_ty =
                return_ty.apply_type_mapping(db, env, &self_mapping, TypeContext::default());
        }
        Self {
            generic_context: self
                .generic_context
                .and_then(|generic_context| generic_context.remove_self(db, binding_context)),
            definition: self.definition,
            extras: SignatureExtras::new(
                self.source_overload_index_raw(),
                receiver_constraints,
                self.is_paramspec_value(),
            ),
            parameters,
            return_ty,
            narrowing_guards: self.narrowing_guards.clone(),
            deferred_assertions: self.deferred_assertions,
            raises: self.raises,
        }
    }

    /// Returns whether a concrete receiver violates a direct receiver type variable's domain.
    ///
    /// Unbounded or non-concrete receivers do not provably violate the domain and return `false`,
    /// leaving the original receiver relation available to normal inference. Transparent PEP 695
    /// receiver aliases are resolved by the caller before this check.
    ///
    /// ```python
    /// class C:
    ///     def method[T: int](self: T) -> None: ...
    /// ```
    fn receiver_violates_typevar_domain(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        receiver: Type<'db>,
        typevar: BoundTypeVarInstance<'db>,
    ) -> bool {
        let Some(domain) = typevar.typevar(db).bound_or_constraints(db, env) else {
            return false;
        };
        if receiver.has_typevar(db, env) {
            return false;
        }
        // a bound naming another type variable describes a relation, not a domain the receiver
        // can be measured against on its own
        if typevar.typevar(db).bound_mentions_typevars(db) {
            return false;
        }
        // basedpython: a use-site projection is a *view* of the receiver — `S[out int]` is an
        // `S[int]` a caller has undertaken only to read. Whether it satisfies the domain is a
        // question about the object, and the object is the same one, so a projected receiver is
        // never provably in violation. Judging the view instead rejects every overload of every
        // method reached through one.
        if receiver.has_use_site_projection(db, env) {
            return false;
        }

        !match domain {
            TypeVarBoundOrConstraints::UpperBound(bound) => {
                receiver.is_assignable_to(db, env, bound.top_materialization(db, env))
            }
            TypeVarBoundOrConstraints::Constraints(constraints) => {
                constraints.elements(db).iter().any(|constraint| {
                    receiver.is_assignable_to(db, env, constraint.top_materialization(db, env))
                })
            }
        }
    }

    /// Specializes this signature using the type variables determined by its bound receiver.
    ///
    /// Matching the receiver can constrain type variables that occur elsewhere in the signature.
    /// Exact bounds determine an unambiguous specialization; one-sided constraints remain
    /// available to normal call inference. A `ParamSpec` can capture multiple overloads, so one
    /// signature can expand into several. The receiver remains in each returned signature so
    /// bound-method calls can still check it and report receiver-related diagnostics.
    pub(crate) fn specialize_for_bound_receiver(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        receiver_type: Type<'db>,
        typing_self_type: Type<'db>,
    ) -> Option<CallableSignature<'db>> {
        let bound_signature =
            self.bind_self_with_receiver(db, env, Some(receiver_type), Some(typing_self_type));
        let Some(receiver_constraints) = bound_signature.receiver_constraints() else {
            return Some(CallableSignature::single(self.clone()));
        };

        let inferable = self.inferable_typevars(db);
        let constraints = ConstraintSetBuilder::new();
        let budget = ConstructionBudget::default();
        let build = constraints.with_budget(&budget);
        let when = receiver_constraints.when_assignable(db, env, build, |receiver, annotation| {
            // A stand-alone receiver check has no active signature comparison to reuse.
            let Some(when) = receiver.inference_relation(
                db,
                env,
                annotation,
                inferable,
                ConstraintProvenance::INFERRED,
            ) else {
                return ConstraintSet::BudgetExceeded;
            };
            build.load_with_provenance(db, env, &when, ConstraintProvenance::INFERRED)
        });

        match when.try_solution_count_up_to(db, env, inferable, 2, &budget) {
            Ok(Some(0)) => return None,
            Ok(Some(1)) => {}
            // Each receiver path can leave a different type variable unconstrained. Preserve the
            // original relation when there are multiple paths or we cannot finish the search.
            _ => return Some(CallableSignature::single(self.clone())),
        }

        let Some(generic_context) = self.generic_context else {
            return Some(CallableSignature::single(self.clone()));
        };

        let mut builder = SpecializationBuilder::new(db, env, &constraints, generic_context);
        builder.add_constraint_set(when).ok()?;
        let concrete_class_receiver =
            matches!(receiver_type, Type::ClassLiteral(_) | Type::GenericAlias(_));
        let callable_receiver = generic_context
            .variables(db)
            .any(|typevar| typevar.is_paramspec(db))
            && receiver_type.try_upcast_to_callable(db, env).is_some();
        let specialization = builder.build_merged_with(|typevar, bounds| {
            if let Some(bounds) = bounds
                && bounds.as_exact(db, env).is_some()
                && let Some(solution) =
                    CandidateSolutions::default_solve(db, env, &constraints, bounds).as_type()
            {
                return Some(solution);
            }

            // A callable receiver supplies its parameter list even when the bound method uses
            // the ParamSpec only in contravariant parameter positions.
            if let Some(bounds) = bounds
                && (concrete_class_receiver || callable_receiver)
                && (typevar.is_paramspec(db)
                    || bound_signature
                        .variance_of(db, env, typevar.identity(db))
                        .evaluate(db)
                        .is_covariant())
                && bounds
                    .inference_lower()
                    .is_some_and(|lower| !lower.is_never())
                && let Some(solution) =
                    CandidateSolutions::default_solve(db, env, &constraints, bounds).as_type()
            {
                return Some(solution);
            }

            Some(Type::TypeVar(typevar))
        });

        let type_mapping =
            TypeMapping::ApplySpecialization(ApplySpecialization::specialization(specialization));
        let mut specialized = CallableSignature::single(self.clone()).apply_type_mapping_impl(
            db,
            &type_mapping,
            TypeContext::default(),
            &ApplyTypeMappingVisitor::new(env),
        );

        // The captured `ParamSpec` can carry overload indices from another callable. Keep
        // this method's overload index so call diagnostics refer to the correct declaration.
        for signature in &mut specialized.overloads {
            signature.set_source_overload_index(self.source_overload_index_raw());
        }

        Some(specialized)
    }

    /// Returns `true` if this signature's first parameter can accept the bound `self` type.
    ///
    /// This is used to prune impossible overloads when a method is bound to a concrete receiver.
    /// If a signature has no positional first parameter, we conservatively keep it.
    fn can_bind_self_to(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        self_type: Type<'db>,
    ) -> bool {
        // A dynamic receiver might be compatible with any explicit receiver annotation.
        if self_type.is_dynamic() {
            return true;
        }

        // Inferred receiver annotations describe the method owner, rather than constraining which
        // overload is exposed for a bound receiver. Only explicit receiver annotations can prune.
        let Some(mut expected_self_ty) = self.parameters.explicit_positional_receiver_annotation()
        else {
            return true;
        };

        let accepts_any_or_exact_self =
            |ty: Type<'db>| ty.is_dynamic() || ty.is_object() || ty == self_type;

        // Avoid the more expensive normalization below for receiver annotations that already
        // accept all values, or already exactly match the bound receiver.
        if accepts_any_or_exact_self(expected_self_ty) {
            return true;
        }

        expected_self_ty = expected_self_ty.bind_self_typevars(db, env, self_type);

        // `Self` binding can make the receiver annotation trivially compatible.
        if accepts_any_or_exact_self(expected_self_ty) {
            return true;
        }

        // A specialized receiver can make generic receiver annotations concrete enough to compare.
        if let Some((_, self_specialization)) = self_type.class_specialization(db, env) {
            expected_self_ty =
                expected_self_ty.apply_optional_specialization(db, Some(self_specialization));

            // Specialization can also make the receiver annotation trivially compatible.
            if accepts_any_or_exact_self(expected_self_ty) {
                return true;
            }
        }

        let constraints = ConstraintSetBuilder::new();
        let inferable = self.inferable_typevars(db);
        self_type
            .when_assignable_to(
                db,
                env,
                expected_self_ty,
                constraints.unlimited(),
                inferable,
            )
            .is_always_satisfied(db, env, inferable)
    }

    pub(crate) fn has_explicit_positional_receiver_annotation(&self) -> bool {
        self.parameters
            .explicit_positional_receiver_annotation()
            .is_some()
    }

    /// Returns whether the receiver can determine a method type variable used elsewhere.
    ///
    /// Receiver-only variables cannot affect the rest of the signature, class type variables are
    /// handled by class or constructor inference, and `typing.Self` is handled by receiver binding.
    pub(crate) fn has_receiver_determined_method_typevar(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> bool {
        let Some(annotation) = self.parameters.explicit_positional_receiver_annotation() else {
            return false;
        };
        let Some(generic_context) = self.generic_context else {
            return false;
        };
        let Some(definition) = self.definition else {
            return false;
        };

        let mut typevars = match annotation {
            Type::TypeVar(typevar) => Either::Left(std::iter::once(typevar)),
            Type::SubclassOf(subclass) if let Some(typevar) = subclass.into_type_var() => {
                Either::Left(std::iter::once(typevar))
            }
            _ => Either::Right(generic_context.variables(db)),
        };

        typevars.any(|typevar| {
            let variable = typevar.typevar(db);
            let identity = variable.identity(db);

            typevar.binding_context(db).definition() == Some(definition)
                && !variable.is_self(db)
                && annotation.references_typevar_through_aliases(db, env, identity)
                && (self
                    .return_ty
                    .references_typevar_through_aliases(db, env, identity)
                    || self.parameters.iter().skip(1).any(|parameter| {
                        parameter
                            .annotated_type()
                            .references_typevar_through_aliases(db, env, identity)
                    }))
        })
    }

    /// basedpython: this signature with `Self` substituted inside its type variables' bounds.
    ///
    /// Returns a clone unchanged where no bound names `Self`, which is nearly every signature.
    pub(crate) fn with_self_bounded_typevars(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        self_type: Type<'db>,
    ) -> Self {
        let Some(generic_context) = self.generic_context else {
            return self.clone();
        };
        if !generic_context.has_self_bounded_variable(db, env) {
            return self.clone();
        }
        let binding_context = self.definition.map(BindingContext::Definition);
        let bind_self =
            TypeMapping::BindSelf(SelfBinding::new(db, env, self_type, binding_context));
        let visitor = ApplyTypeMappingVisitor::new(env);

        // The bound is read off the type variable wherever it turns up, not off this list, so
        // every occurrence has to become the rewritten variable — in the parameters and the
        // return as much as here.
        let mut signature = self.clone();
        for variable in generic_context.variables(db) {
            let rewritten = variable.map_bound_or_constraints(db, |original| {
                Some(original?.apply_type_mapping_impl(db, env, &bind_self, &visitor))
            });
            if rewritten == variable {
                continue;
            }
            let substitute = TypeMapping::ApplySpecialization(ApplySpecialization::Single(
                variable,
                Type::TypeVar(rewritten),
                AliasPolicy::Expand,
            ));
            signature = signature.apply_type_mapping_impl(
                db,
                &substitute,
                TypeContext::default(),
                &visitor,
            );
        }
        signature
    }

    pub(crate) fn has_implicit_positional_receiver_annotation(&self) -> bool {
        self.parameters
            .get(0)
            .is_some_and(|parameter| parameter.is_positional() && parameter.inferred_annotation)
    }

    /// Returns the receiver's `Self` type variable if it is unused in the rest of the signature.
    fn unused_self_typevar(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<BoundTypeVarInstance<'db>> {
        let (receiver, parameters) = self.parameters.as_slice().split_first()?;
        let typevar = match receiver.annotated_type() {
            Type::TypeVar(typevar) => typevar,
            Type::SubclassOf(subclass) => subclass.into_type_var()?,
            _ => return None,
        };
        (receiver.is_positional()
            && typevar.typevar(db).is_self(db)
            && !self.needs_self_mapping(db, env, parameters))
        .then_some(typevar)
    }

    /// Replaces an unused implicit `Self` receiver with its upper bound.
    pub(super) fn with_unused_self_upper_bound(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<Self> {
        let context = self.generic_context?;
        if context.len(db) != 1 || !self.has_implicit_positional_receiver_annotation() {
            return None;
        }
        let self_typevar = self.unused_self_typevar(db, env)?;
        if !context.contains(db, self_typevar.identity(db)) {
            return None;
        }

        let bound = self_typevar.typevar(db).upper_bound(db, env)?;
        let mut signature = self.clone();
        let receiver = Arc::make_mut(&mut signature.parameters.data)
            .value
            .first_mut()?;
        receiver.annotated_type = match receiver.annotated_type() {
            Type::SubclassOf(_) => bound.to_meta_type(db, env),
            _ => bound,
        };
        signature.generic_context = None;
        Some(signature)
    }

    /// Binds the `Self` receiver if it is unused in the rest of the signature.
    ///
    /// This is purely a performance optimization. Eagerly binding the type of `Self` prevents
    /// unnecessary work from being performed by the constraint solver.
    pub(super) fn bind_unused_self(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        self_type: Type<'db>,
    ) -> Option<Self> {
        let context = self.generic_context?;
        let self_typevar = self.unused_self_typevar(db, env)?;

        // Also ensure that the receiver satisfies the upper bound of `Self`.
        let bound = self_typevar.typevar(db).upper_bound(db, env)?;
        if !self_type.is_assignable_to(db, env, bound) {
            return None;
        }

        // And that `Self` is not referenced by any other type variable, in which case removing it
        // from the generic context may leave it unspecialized.
        //
        // TODO: References to `Self` inside of bounds or defaults should not generally be permitted
        // in the first place, but we still avoid leaving dangling references to `Self` out of principle.
        for typevar in context.variables(db) {
            if typevar.identity(db) == self_typevar.identity(db) {
                continue;
            }

            let bound = typevar.typevar(db).bound_or_constraints(db, env);
            if bound.is_some_and(|bound| match bound {
                TypeVarBoundOrConstraints::UpperBound(bound) => bound.contains_self(db, env),
                TypeVarBoundOrConstraints::Constraints(constraints) => constraints
                    .elements(db)
                    .iter()
                    .any(|constraint| constraint.contains_self(db, env)),
            }) {
                return None;
            }

            if typevar
                .default_type(db)
                .is_some_and(|ty| ty.contains_self(db, env))
            {
                return None;
            }
        }

        let mapping = TypeMapping::ApplySpecialization(ApplySpecialization::Single(
            self_typevar,
            self_type,
            AliasPolicy::Expand,
        ));
        Some(self.apply_type_mapping_impl(
            db,
            &mapping,
            TypeContext::default(),
            &ApplyTypeMappingVisitor::new(env),
        ))
    }

    fn apply_self_with_receiver(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        receiver_type: Type<'db>,
        self_type: Type<'db>,
    ) -> Self {
        let binding_context = self.definition.map(BindingContext::Definition);
        let receiver_mapping = TypeMapping::BindSelf(SelfBinding::new(
            db,
            env,
            receiver_type,
            Some(BindingContext::Synthetic(env.program(db))),
        ));
        let self_mapping =
            TypeMapping::BindSelf(SelfBinding::new(db, env, self_type, binding_context));
        let receiver_visitor = ApplyTypeMappingVisitor::new(env);
        let self_visitor = ApplyTypeMappingVisitor::new(env);
        let receiver_constraints = self
            .map_receiver_constraints(
                db,
                env,
                &receiver_mapping,
                TypeContext::default(),
                &receiver_visitor,
            )
            .and_then(|constraints| {
                constraints.apply_type_mapping(
                    db,
                    env,
                    &self_mapping,
                    TypeContext::default(),
                    &self_visitor,
                )
            });
        if !self.needs_self_mapping(db, env, self.parameters.as_slice()) {
            return Self {
                extras: SignatureExtras::new(
                    self.source_overload_index_raw(),
                    receiver_constraints,
                    self.is_paramspec_value(),
                ),
                ..self.clone()
            };
        }

        let parameters = self.parameters.apply_type_mapping_impl(
            db,
            env,
            &self_mapping,
            TypeContext::default(),
            &self_visitor,
        );
        let return_ty = self.return_ty.apply_type_mapping_impl(
            db,
            env,
            &self_mapping,
            TypeContext::default(),
            &self_visitor,
        );
        Self {
            generic_context: self.generic_context,
            definition: self.definition,
            extras: SignatureExtras::new(
                self.source_overload_index_raw(),
                receiver_constraints,
                self.is_paramspec_value(),
            ),
            parameters,
            return_ty,
            narrowing_guards: self.narrowing_guards.clone(),
            deferred_assertions: self.deferred_assertions,
            raises: self.raises.apply_type_mapping_impl(
                db,
                env,
                &self_mapping,
                TypeContext::default(),
                &self_visitor,
            ),
        }
    }

    fn receiver_constraints_when_satisfied<'c>(
        &self,
        db: &'db dyn Db,
        checker: &TypeRelationChecker<'_, 'c, 'db>,
    ) -> ConstraintSet<'db, 'c> {
        let Some(constraints) = self.receiver_constraints() else {
            return checker.always();
        };
        // A receiver can refer to the protocol whose method we are comparing. Keep these checks
        // in the same relation so the receiver does not restart comparisons of those signatures.
        let mut assignability_checker = checker.clone();
        assignability_checker.relation = TypeRelation::Assignability;
        assignability_checker.typevar_evaluation = TypeVarEvaluation::Lazy;
        let assignability = constraints.when_assignable(
            db,
            checker.env,
            checker.constraints,
            |receiver, annotation| {
                // Computing receiver eligibility is silent. Isolate it while collecting
                // diagnostics so its recursive comparisons cannot change the explanation.
                if checker.is_context_collection_enabled() {
                    let when = receiver.when_constraint_set_assignable_to_owned(
                        db,
                        checker.env,
                        annotation,
                        checker.inferable,
                    );
                    checker.constraints.load_with_provenance(
                        db,
                        checker.env,
                        &when,
                        checker.provenance,
                    )
                } else {
                    assignability_checker.check_type_pair(db, receiver, annotation)
                }
            },
        );
        if checker.relation == TypeRelation::Assignability {
            return assignability;
        }
        assignability.and(db, checker.constraints, || {
            constraints.relations.iter().when_all(
                db,
                checker.constraints,
                |&(receiver, annotation)| checker.check_type_pair(db, receiver, annotation),
            )
        })
    }

    fn map_receiver_constraints(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        type_mapping: &TypeMapping<'_, 'db>,
        tcx: TypeContext<'db>,
        visitor: &ApplyTypeMappingVisitor<'_, 'db>,
    ) -> Option<ReceiverConstraints<'db>> {
        self.receiver_constraints()?
            .apply_type_mapping(db, env, type_mapping, tcx, visitor)
    }

    pub(super) fn receiver_constraint_types(&self) -> impl Iterator<Item = Type<'db>> + '_ {
        self.receiver_constraints()
            .into_iter()
            .flat_map(ReceiverConstraints::types)
    }

    /// Returns this signature with the given specialization applied to parameters and return type.
    pub(super) fn apply_specialization(
        &self,
        db: &'db dyn Db,
        specialization: Specialization<'db>,
    ) -> Self {
        let env = &ProgramEnvironment::from_program(specialization.generic_context(db).program(db));
        let type_mapping =
            TypeMapping::ApplySpecialization(ApplySpecialization::specialization(specialization));
        self.apply_type_mapping_impl(
            db,
            &type_mapping,
            TypeContext::default(),
            &ApplyTypeMappingVisitor::new(env),
        )
    }

    /// Specializes a partial's full signature before matching its bound arguments again.
    pub(crate) fn specialize_for_partial_application(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        partial_application: &PartialApplication<'db>,
        inference: Option<TypeVarInference<'db>>,
        unspecialized_return_ty: Type<'db>,
        numeric: NumericPromotion,
    ) -> Self {
        let signature_specialization = self.partial_application_specialization(
            db,
            env,
            partial_application,
            inference,
            numeric,
        );
        let signature = signature_specialization.map_or_else(
            || self.clone(),
            |specialization| self.apply_specialization(db, specialization),
        );

        let return_ty = signature_specialization.map_or_else(
            || unspecialized_return_ty,
            |specialization| unspecialized_return_ty.apply_specialization(db, specialization),
        );

        signature.with_return_type(return_ty)
    }

    /// Reduces a specialized signature using bindings matched against that same signature.
    pub(crate) fn partially_apply(
        &self,
        db: &'db dyn Db,
        partial_application: &PartialApplication<'db>,
    ) -> Self {
        let parameters = self.parameters().as_slice();
        let mut remaining = Vec::with_capacity(parameters.len());
        let mut first_keyword_bound_positional_or_keyword = None;
        for (index, parameter) in parameters.iter().enumerate() {
            if partial_application.is_positionally_bound(index) {
                continue;
            }

            let parameter = partial_application.keyword_default(index).map_or_else(
                || parameter.clone(),
                |default_ty| parameter.clone().with_default_type(default_ty),
            );

            if first_keyword_bound_positional_or_keyword.is_none()
                && partial_application.is_keyword_bound(index)
                && matches!(parameter.kind(), ParameterKind::PositionalOrKeyword { .. })
            {
                first_keyword_bound_positional_or_keyword = Some(remaining.len());
            }

            remaining.push(parameter);
        }

        // Expand `P.args`/`P.kwargs` while the pair is still adjacent. The keyword-only reshuffle
        // below can separate them, which would otherwise prevent expansion.
        let remaining = self
            .parameters
            .with_transformed_parameters(remaining)
            .expand_paramspec_variadics(db);

        let mut reordered = Vec::with_capacity(remaining.len());
        let mut keyword_only = Vec::new();
        let mut keyword_variadic = Vec::new();
        for (index, parameter) in remaining.iter().cloned().enumerate() {
            let parameter = if first_keyword_bound_positional_or_keyword
                .is_some_and(|first_bound_index| index >= first_bound_index)
                && matches!(parameter.kind(), ParameterKind::PositionalOrKeyword { .. })
            {
                parameter.positional_or_keyword_to_keyword_only()
            } else {
                parameter
            };

            if parameter.is_keyword_variadic() {
                keyword_variadic.push(parameter);
            } else if parameter.is_keyword_only() {
                keyword_only.push(parameter);
            } else {
                reordered.push(parameter);
            }
        }

        reordered.extend(keyword_only);
        reordered.extend(keyword_variadic);

        let reordered = remaining.with_transformed_parameters(reordered);

        self.clone().with_parameters(reordered)
    }

    /// Requires the caller to supply an override for a keyword bound by a partial.
    pub(super) fn requiring_keyword(self, name: &str, expected: Type<'db>) -> Option<Self> {
        let mut parameters = self.parameters.as_slice().to_vec();
        let default = parameters
            .iter_mut()
            .find_map(|parameter| match &mut parameter.kind {
                ParameterKind::PositionalOrKeyword {
                    name: keyword,
                    default_type,
                }
                | ParameterKind::KeywordOnly {
                    name: keyword,
                    default_type,
                } if keyword == name => Some(default_type),
                _ => None,
            });
        if let Some(default) = default {
            *default = None;
        } else if let Some((index, kwargs)) = self.parameters.keyword_variadic() {
            let keyword = Parameter::keyword_only(Name::new(name))
                .with_annotated_type(expected)
                .with_definition(kwargs.definition())
                .with_source_parameter_index(kwargs.source_parameter_index());
            parameters.insert(index, keyword);
        } else {
            return None;
        }
        let parameters = self.parameters.with_transformed_parameters(parameters);
        Some(self.with_parameters(parameters))
    }

    /// Returns the specialization used for the callable signature exposed by a partial object.
    ///
    /// Surviving type variables that still appear in the reduced parameter list may need a more
    /// specific specialization than the plain return-type view.
    fn partial_application_specialization(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        partial_application: &PartialApplication<'db>,
        inference: Option<TypeVarInference<'db>>,
        numeric: NumericPromotion,
    ) -> Option<Specialization<'db>> {
        let inference = inference?;
        let generic_context = self
            .generic_context
            .unwrap_or_else(|| inference.generic_context(db));

        let promoted_typevars: FxHashSet<BoundTypeVarIdentity<'db>> = generic_context
            .variables(db)
            .filter(|typevar| {
                self.parameters
                    .iter()
                    .enumerate()
                    .filter(|(index, _)| !partial_application.is_positionally_bound(*index))
                    .any(|(_, parameter)| {
                        parameter.annotated_type().references_typevar(
                            db,
                            env,
                            typevar.typevar(db).identity(db),
                        )
                    })
            })
            .map(|typevar| typevar.identity(db))
            .collect();

        if promoted_typevars.is_empty() {
            return Some(inference.merged_specialization(db));
        }

        Some(
            inference.merged_specialization_with(db, |typevar, inferred| {
                promoted_typevars.contains(&typevar.identity(db)).then(|| {
                    inferred.map_or(Type::TypeVar(typevar), |ty| {
                        ty.promote_numbers(db, env, numeric)
                    })
                })
            }),
        )
    }

    fn needs_self_mapping(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        parameters: &[Parameter<'db>],
    ) -> bool {
        self.return_ty.contains_self(db, env)
            || parameters
                .iter()
                .any(|parameter| parameter.annotated_type().contains_self(db, env))
            // a type parameter of this signature can be bounded by `Self`
            // (`def method[T: Self]`). that bound is evaluated lazily, so it is invisible to
            // `contains_self`, but it still has to be rewritten for the bound to constrain anything
            || self.generic_context.is_some_and(|generic_context| {
                generic_context
                    .variables(db)
                    .any(|typevar| typevar.bounds_mention_self(db, env))
            })
    }

    fn inferable_typevars(&self, db: &'db dyn Db) -> TypeVarSet<'db> {
        match self.generic_context {
            Some(generic_context) => generic_context.inferable_typevars(db),
            None => TypeVarSet::None,
        }
    }

    fn is_non_generic(&self) -> bool {
        self.generic_context.is_none()
    }

    /// basedpython: this signature as it read before an unannotated parameter opened a hole, or
    /// `None` when it is generic for some other reason.
    ///
    /// A hole is an unannotated parameter wearing a name, and opening one makes the signature
    /// generic. A check that deliberately handles only non-generic signatures would otherwise stop
    /// looking at every unannotated `def` the moment signature recovery is turned on — not because
    /// there is a type-variable domain to reason about, but because recovery put one there.
    ///
    /// Each hole goes back to the gradual type it stands in for rather than to whatever bounds it,
    /// so such a check keeps exactly the reach it had and gains no new reports of its own — a
    /// bound is recovered information, and deciding what to do with it is the business of a check
    /// written for it.
    pub(crate) fn without_inferred_parameter_holes(&self, db: &'db dyn Db) -> Option<Self> {
        let is_hole = |ty: Type<'db>| {
            matches!(ty, Type::TypeVar(bound_typevar)
                if bound_typevar.typevar(db).kind(db) == TypeVarKind::InferredParameter)
        };

        // an overload implementation takes its parameter types from the overloads, so it can carry
        // their holes while having no generic context of its own — the erasure below still has to
        // run, and only a variable that is *not* a hole means there is a real domain to skip for
        if let Some(generic_context) = self.generic_context
            && !generic_context
                .variables(db)
                .all(|variable| variable.typevar(db).kind(db) == TypeVarKind::InferredParameter)
        {
            return None;
        }

        let erase = |ty: Type<'db>| if is_hole(ty) { Type::unknown() } else { ty };

        let mut erased = self.clone();
        for parameter in &mut Arc::make_mut(&mut erased.parameters.data).value {
            if !is_hole(parameter.annotated_type) {
                continue;
            }
            parameter.annotated_type = Type::unknown();
            // opening the hole is what cleared this; a parameter nobody annotated reads as one
            // again, which is what tells a relation the position is gradual rather than declared
            parameter.inferred_annotation = true;
        }
        erased.return_ty = erase(erased.return_ty);
        erased.generic_context = None;
        Some(erased)
    }

    /// Return whether this non-generic implementation accepts the arguments of a non-generic
    /// overload, and the relation error context if it does not.
    ///
    /// This is a deliberately narrow first pass for overload implementation consistency. Generic
    /// signatures need additional type-variable-domain handling and should be left to the full
    /// implementation.
    pub(crate) fn non_generic_implementation_parameters_consistency_with(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        overload: &Self,
    ) -> ParameterConsistency<'db> {
        debug_assert!(self.is_non_generic());
        debug_assert!(overload.is_non_generic());

        let implementation = self.clone().with_return_type(Type::unknown());
        let overload = overload.clone().with_return_type(Type::unknown());
        let constraints = ConstraintSetBuilder::new();
        let visitors = RelationVisitors::new(constraints.unlimited());
        let materialization_visitor = ApplyTypeMappingVisitor::new(env);
        let checker = TypeRelationChecker::constraint_set_assignability(
            TypeVarSet::None,
            &visitors,
            &materialization_visitor,
        )
        .with_error_context();

        let is_consistent = checker
            .check_signature_pair(db, &implementation, &overload)
            .is_always_satisfied(db, env, TypeVarSet::None);

        if is_consistent {
            ParameterConsistency::Consistent
        } else {
            ParameterConsistency::Inconsistent(checker.into_error_context())
        }
    }

    /// Return whether a non-generic overload return type is assignable to a non-generic
    /// implementation return type, and the relation error context if it is not.
    pub(crate) fn non_generic_implementation_return_type_consistency_with(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        overload: &Self,
    ) -> ReturnTypeConsistency<'db> {
        debug_assert!(self.is_non_generic());
        debug_assert!(overload.is_non_generic());

        let constraints = ConstraintSetBuilder::new();
        let visitors = RelationVisitors::new(constraints.unlimited());
        let materialization_visitor = ApplyTypeMappingVisitor::new(env);
        let checker = TypeRelationChecker::new(
            TypeRelation::Assignability,
            TypeVarSet::None,
            &visitors,
            &materialization_visitor,
        )
        .with_error_context();

        let is_consistent = checker
            .check_type_pair(db, overload.return_ty, self.return_ty)
            .is_always_satisfied(db, env, TypeVarSet::None);

        if is_consistent {
            ReturnTypeConsistency::Consistent
        } else {
            ReturnTypeConsistency::Inconsistent(checker.into_error_context())
        }
    }

    /// Create a new signature with the given definition.
    pub(crate) fn with_definition(self, definition: Option<Definition<'db>>) -> Self {
        Self { definition, ..self }
    }

    /// Records this signature's position in its defining function's overload list.
    pub(crate) fn with_source_overload_index(mut self, index: Option<usize>) -> Self {
        let index = index
            .and_then(|index| u32::try_from(index).ok())
            .and_then(|index| index.checked_add(1))
            .and_then(NonZeroU32::new);
        self.set_source_overload_index(index);
        self
    }

    fn set_source_overload_index(&mut self, index: Option<NonZeroU32>) {
        if let Some(extras) = self.extras.as_deref_mut() {
            extras.source_overload_index = index;
            if index.is_none()
                && extras.receiver_constraints.is_none()
                && !extras.is_paramspec_value
            {
                self.extras = None;
            }
        } else {
            self.extras = SignatureExtras::new(index, None, false);
        }
    }

    fn source_overload_index_raw(&self) -> Option<NonZeroU32> {
        self.extras
            .as_ref()
            .and_then(|extras| extras.source_overload_index)
    }

    fn receiver_constraints(&self) -> Option<&ReceiverConstraints<'db>> {
        self.extras
            .as_ref()
            .and_then(|extras| extras.receiver_constraints.as_ref())
    }

    /// Returns this signature's position in its defining function's overload list.
    pub(crate) fn source_overload_index(&self) -> Option<usize> {
        self.source_overload_index_raw()
            .map(|index| index.get() as usize - 1)
    }

    /// Create a new signature with the given parameters.
    fn with_parameters(self, parameters: Parameters<'db>) -> Self {
        Self { parameters, ..self }
    }

    /// basedpython: this signature with the keyword-only `suffix_params` added: see
    /// [`Parameters::with_keyword_suffix`]
    pub(super) fn with_keyword_suffix(
        self,
        db: &'db dyn Db,
        suffix_params: impl IntoIterator<Item = Parameter<'db>>,
    ) -> Self {
        let parameters = self.parameters.with_keyword_suffix(db, suffix_params);
        self.with_parameters(parameters)
    }

    /// Create a new signature with the given return type.
    pub(crate) fn with_return_type(self, return_ty: Type<'db>) -> Self {
        Self { return_ty, ..self }
    }

    /// basedpython: this signature as python calls an operator dunder, with one operand passed
    /// positionally: `(operand, /) -> R`. a variadic parameter takes the operand as one of its
    /// arguments, and a parameter after it that has a default, or gathers what is left, is left
    /// out, as is the operand's own default. `None` where the call can't bind: the operand is keyword-only, or another parameter
    /// is required. a gradual parameter list takes it as it is
    pub(crate) fn as_called_with_operand(&self) -> Option<Self> {
        let kind = self.parameters.kind();
        if !matches!(kind, ParametersKind::Standard) {
            return Some(self.clone());
        }
        let mut parameters = self.parameters.iter();
        let first = parameters.next()?;
        // the operand is always passed, so a default it has never applies
        let operand = match first.kind() {
            ParameterKind::PositionalOnly { .. }
            | ParameterKind::PositionalOrKeyword { .. }
            | ParameterKind::Variadic { .. } => Parameter::positional_only(first.name().cloned())
                .with_annotated_type(first.annotated_type()),
            ParameterKind::KeywordOnly { .. } | ParameterKind::KeywordVariadic { .. } => {
                return None;
            }
        };
        if parameters.any(|parameter| {
            !parameter.has_default() && !parameter.is_variadic() && !parameter.is_keyword_variadic()
        }) {
            return None;
        }
        Some(
            self.clone()
                .with_parameters(Parameters::new([operand], kind)),
        )
    }

    /// the same signature with the parameter at `index` annotated `annotated_type`
    pub(crate) fn with_parameter_type(self, index: usize, annotated_type: Type<'db>) -> Self {
        let kind = self.parameters.kind();
        let parameters: Vec<Parameter<'db>> = self
            .parameters
            .iter()
            .enumerate()
            .map(|(position, parameter)| {
                if position == index {
                    parameter.clone().with_annotated_type(annotated_type)
                } else {
                    parameter.clone()
                }
            })
            .collect();
        self.with_parameters(Parameters::new(parameters, kind))
    }

    /// basedpython: the two ways a `decorator def` declared by this signature is called.
    ///
    /// `decorator def d(fn: (int) -> None, option: bool = False) -> str` is applied as `@d`, which
    /// calls it with the decorated function, and as `@d(option=True)`, which calls it with the
    /// options alone and decorates with what that returns. So it is called as
    ///
    /// ```text
    /// (fn: (int) -> None, *, option: bool = False) -> str
    /// (*, option: bool = False) -> ((int) -> None) -> str
    /// ```
    ///
    /// The options are keyword-only in both: the lowering writes one dispatcher for the two
    /// shapes, and it can only tell them apart by whether it was given the function positionally.
    ///
    /// `self` is the signature as callers see it and `lexical` the same signature with the type
    /// variables of a returned callable still bound to the function — the form the second shape's
    /// returned callable is built from, since its parameter and return type move into it.
    ///
    /// `None` when the declaration is not one the lowering can write a dispatcher for: it must
    /// take the decorated function as its first parameter, positionally and without a default, and
    /// every other parameter must be one a keyword can name and must have a default.
    pub(super) fn decorator_keyword_overloads(
        db: &'db dyn Db,
        public: &Self,
        lexical: &Self,
        definition: Definition<'db>,
    ) -> Option<[Self; 2]> {
        let shape = |signature: &Self| {
            let mut parameters = signature.parameters().iter();
            let decorated = parameters.next()?;
            if !decorated.is_positional() || decorated.has_default() {
                return None;
            }
            let options = parameters
                .map(|option| {
                    option
                        .has_default()
                        .then(|| option.clone().into_keyword_only())
                        .flatten()
                })
                .collect::<Option<Vec<_>>>()?;
            Some((decorated.clone(), options))
        };

        let (decorated, options) = shape(public)?;
        let called_with_the_function = public.clone().with_parameters(Parameters::standard(
            std::iter::once(decorated).chain(options.clone()),
        ));

        let (decorated, options) = shape(lexical)?;
        let decorating = Type::Callable(CallableType::single(
            db,
            Self::new(
                Parameters::standard([decorated.into_positional_only()?]),
                lexical.return_ty,
            ),
        ));
        let options = Parameters::standard(options);
        let (generic_context, decorating) = GenericContext::remove_callable_only_typevars(
            db,
            lexical.generic_context,
            &options,
            decorating,
            definition,
        );
        let called_with_the_options = Self::new_generic(generic_context, options, decorating)
            .with_definition(Some(definition));

        Some([called_with_the_function, called_with_the_options])
    }
}

impl<'db> VarianceInferable<'db> for &Signature<'db> {
    fn build_variance_term(self, context: &VarianceContext<'_, 'db>) -> VarianceTerm<'db> {
        tracing::trace!(
            "Checking variance of `{tvar}` in `{self:?}`",
            tvar = context.typevar.identity.name(context.db)
        );

        let parameter_variance = |parameter: &Parameter<'db>| {
            parameter
                .annotated_type()
                .with_polarity(TypeVarVariance::Contravariant)
                .build_variance_term(context)
        };

        let parameter_variances = if let Some((prefix_parameters, paramspec, suffix_parameters)) =
            self.parameters.as_paramspec_with_prefix_and_suffix()
        {
            Either::Left(
                prefix_parameters
                    .iter()
                    .map(parameter_variance)
                    .chain(std::iter::once(
                        Type::TypeVar(paramspec)
                            .with_polarity(TypeVarVariance::Contravariant)
                            .build_variance_term(context),
                    ))
                    .chain(suffix_parameters.iter().map(parameter_variance)),
            )
        } else {
            Either::Right(self.parameters.iter().map(parameter_variance))
        };

        // basedpython: a bound on one of the signature's own type parameters can name another
        // type parameter, as `Y` in `[B: Y](b: B) -> R`. a wider upper bound lets the callable
        // be called with more, so the bound is contravariant, as a parameter's type is. a
        // wider lower bound lets it be called with less, and a constraint is one of the
        // exact types it may be called with. a bound naming a sibling, `R: T` in `def f[T, R:
        // T]`, is no position of `T` at all: a call solves the two together
        let binds_typevar = self
            .generic_context
            .is_some_and(|generic_context| generic_context.contains(context.db, context.typevar));
        let bound_variances = self
            .generic_context
            .iter()
            .filter(|_| !binds_typevar)
            .flat_map(|generic_context| generic_context.variables(context.db))
            // the bound of a method's `Self` is its class, and the receiver it types is the
            // instance a member is looked up on, which constrains no variance
            .filter(|bound_typevar| !bound_typevar.typevar(context.db).is_self(context.db))
            .flat_map(|bound_typevar| {
                let typevar = bound_typevar.typevar(context.db);
                let upper = match typevar.bound_or_constraints(context.db, context.env) {
                    Some(TypeVarBoundOrConstraints::UpperBound(bound)) => {
                        vec![bound.with_polarity(TypeVarVariance::Contravariant)]
                    }
                    Some(TypeVarBoundOrConstraints::Constraints(constraints)) => constraints
                        .elements(context.db)
                        .iter()
                        .map(|constraint| constraint.with_polarity(TypeVarVariance::Invariant))
                        .collect(),
                    None => Vec::new(),
                };
                upper.into_iter().chain(
                    typevar
                        .lower_bound(context.db)
                        .map(|lower| lower.with_polarity(TypeVarVariance::Covariant)),
                )
            })
            .map(|bound| bound.build_variance_term(context));

        // what a call narrows by is relied on like what it returns: `-> v is M else v is not S`
        // on a method makes its class covariant in `M` and contravariant in `S`
        let guard_variances = self.narrowing_guards.iter().flat_map(|guard| {
            guard
                .kind
                .polarized_types()
                .map(move |(ty, polarity)| ty.with_polarity(polarity).build_variance_term(context))
        });

        VarianceTerm::join(
            context.db,
            itertools::chain!(
                parameter_variances,
                bound_variances,
                Some(self.return_ty.build_variance_term(context)),
                guard_variances,
            ),
        )
    }
}

impl<'c, 'db> TypeRelationChecker<'_, 'c, 'db> {
    /// Fast path for unary callable assignability: compare overload sets by aggregating
    /// overlapping parameter domains and return types.
    ///
    /// This is intentionally accept-only. If the probe does not definitely succeed, it returns
    /// `None` and callers should fall back to legacy per-overload relation checks.
    fn try_unary_overload_aggregate_relation(
        &self,
        db: &'db dyn Db,
        source_signatures: &[Signature<'db>],
        target_signature: &Signature<'db>,
    ) -> Option<ConstraintSet<'db, 'c>> {
        if !target_signature.supports_overload_aggregation(db, self.inferable)
            || !source_signatures
                .iter()
                .all(|signature| signature.supports_overload_aggregation(db, self.inferable))
        {
            return None;
        }

        let other_parameter_type = target_signature.single_required_positional_parameter_type()?;
        // Keep this aggregate path narrowly scoped to unary target callables whose parameter
        // domain is an explicit union.
        //
        // Broader overload-set assignability (non-union unary domains, higher arity,
        // typevars/dynamic interactions) needs dedicated relation logic.
        if !matches!(other_parameter_type, Type::Union(_)) {
            return None;
        }

        let env = self.env;
        let is_unary_overload_aggregate_candidate_type = |ty: Type<'db>| {
            // Keep aggregate probing away from inference-sensitive shapes and defer them to the
            // legacy path, which already handles dynamic/typevar interactions.
            !ty.has_dynamic(db, env) && !ty.has_typevar_or_typevar_instance(db, env)
        };

        if !is_unary_overload_aggregate_candidate_type(other_parameter_type)
            || !is_unary_overload_aggregate_candidate_type(target_signature.return_ty)
        {
            return None;
        }

        let mut parameter_type_union = UnionBuilder::new(db, env);
        let mut return_type_union = UnionBuilder::new(db, env);
        let mut has_overlapping_domain = false;

        for self_signature in source_signatures {
            let self_parameter_type = self_signature.single_required_positional_parameter_type()?;
            if !is_unary_overload_aggregate_candidate_type(self_parameter_type)
                || !is_unary_overload_aggregate_candidate_type(self_signature.return_ty)
            {
                return None;
            }
            let disjoint = self.as_disjointness_checker().check_type_pair(
                db,
                self_parameter_type,
                other_parameter_type,
            );

            if try_constraint!(self.try_is_always_satisfied(db, disjoint)) {
                continue;
            }

            has_overlapping_domain = true;
            parameter_type_union = parameter_type_union.add(self_parameter_type);
            return_type_union = return_type_union.add(self_signature.return_ty);
        }

        if !has_overlapping_domain {
            return None;
        }

        // Function assignability here is parameter-contravariant and return-covariant.
        let parameters_cover_target =
            self.check_type_pair(db, other_parameter_type, parameter_type_union.build());
        let returns_match_target =
            || self.check_type_pair(db, return_type_union.build(), target_signature.return_ty);
        let aggregate_relation =
            parameters_cover_target.and(db, self.constraints, returns_match_target);
        try_constraint!(self.try_is_always_satisfied(db, aggregate_relation))
            .then_some(aggregate_relation)
    }

    pub(super) fn check_callable_signature_pair(
        &self,
        db: &'db dyn Db,
        source: &CallableSignature<'db>,
        target: &CallableSignature<'db>,
    ) -> ConstraintSet<'db, 'c> {
        self.check_callable_signature_pair_inner(db, &source.overloads, &target.overloads)
    }

    /// If both `P` and `Q` capture the same callback, each can specialize its binders
    /// independently. Keying a binder by the receiving `ParamSpec` also preserves its
    /// identity when the solver re-derives the capture after a return type substitution.
    fn paramspec_capture(
        &self,
        db: &'db dyn Db,
        signatures: &[Signature<'db>],
        other: &[Signature<'db>],
    ) -> Option<TypeVarFreshening<'db>> {
        let [other] = other else { return None };
        let (prefix, paramspec, _) = other.parameters.as_paramspec_with_prefix_and_suffix()?;
        if !paramspec.is_inferable(db, self.inferable) {
            return None;
        }
        if let [signature] = signatures
            && let Some((own_prefix, _, _)) =
                signature.parameters.as_paramspec_with_prefix_and_suffix()
            && own_prefix.len() <= prefix.len()
        {
            return None;
        }
        Some(TypeVarFreshening::Capture(paramspec.identity(db)))
    }

    /// A captured signature retains its binders for the forwarded call. Give them
    /// fresh identities so a same-source variable in the caller remains fixed.
    fn freshen_for_paramspec_match(
        &self,
        db: &'db dyn Db,
        overloads: &[Signature<'db>],
        other: &[Signature<'db>],
        inferable: &mut TypeVarSet<'db>,
    ) -> Option<SmallVec<[Signature<'db>; 1]>> {
        let local_context =
            |signature: &Signature<'db>| signature.local_generic_context(self.typevar_evaluation);
        if !overloads.iter().any(|sig| local_context(sig).is_some()) {
            return None;
        }
        let capture = self.paramspec_capture(db, overloads, other);
        let mut contexts = SmallVec::<[GenericContext<'db>; 1]>::new();
        let freshen = |signature: &Signature<'db>| {
            let Some(context) = local_context(signature) else {
                return signature.clone();
            };
            let freshening = capture.or_else(|| {
                // Check for collisions with earlier overloads before interning the combined scope.
                let preceding = contexts.iter().flat_map(|context| context.variables(db));
                let types = signature
                    .types_for_freshening(db)
                    .chain(
                        other
                            .iter()
                            .flat_map(|signature| signature.types_for_freshening(db)),
                    )
                    .chain(inferable.iter(db).chain(preceding).map(Type::TypeVar));
                freshening_delta(db, types, context).map(TypeVarFreshening::Offset)
            });
            let signature = freshening.map_or_else(
                || signature.clone(),
                |freshening| signature.freshen_context(db, self.env, context, freshening),
            );
            contexts.extend(signature.generic_context);
            signature
        };
        let signatures = overloads.iter().map(freshen).collect();
        *inferable = inferable.merge(db, TypeVarSet::from_contexts(db, &contexts));
        Some(signatures)
    }

    /// Implementation of subtyping and assignability between two, possible overloaded, callable
    /// types.
    fn check_callable_signature_pair_inner(
        &self,
        db: &'db dyn Db,
        source: &[Signature<'db>],
        target: &[Signature<'db>],
    ) -> ConstraintSet<'db, 'c> {
        let Ok(result) =
            self.query_callable_signatures(db, source, target, None, CollectConstraints);
        result
    }

    pub(super) fn query_callable_signatures<G: ConstraintGoal<'db, 'c>>(
        &self,
        db: &'db dyn Db,
        source_overloads: &[Signature<'db>],
        target_overloads: &[Signature<'db>],
        source_hint: Option<usize>,
        goal: G,
    ) -> Result<ConstraintSet<'db, 'c>, G::Break> {
        let has_bare_paramspec = || {
            [source_overloads, target_overloads]
                .into_iter()
                .any(|signatures| {
                    CallableSignature::signatures_is_single_paramspec(signatures).is_some()
                })
        };
        // For a single pair, ordinary signature comparison specializes a callback's own
        // ParamSpec. A ParamSpec in the caller's scope can capture the opposite signature.
        // Across overloads, a bare ParamSpec matches the entire set of parameter lists.
        let match_paramspecs = self.typevar_evaluation.is_lazy()
            && match (source_overloads, target_overloads) {
                ([source], [target]) => [source, target].iter().any(|signature| {
                    signature
                        .parameters
                        .as_paramspec_with_prefix_and_suffix()
                        .is_some_and(|(_, paramspec, _)| paramspec.is_inferable(db, self.inferable))
                }),
                _ => has_bare_paramspec(),
            };
        if match_paramspecs && self.inferable != TypeVarSet::All {
            let mut inferable = self.inferable;
            let source = self.freshen_for_paramspec_match(
                db,
                source_overloads,
                target_overloads,
                &mut inferable,
            );
            let target = self.freshen_for_paramspec_match(
                db,
                target_overloads,
                source_overloads,
                &mut inferable,
            );
            let Ok(when) = self
                .with_inferable_typevars(inferable)
                .check_callable_overloads(
                    db,
                    source.as_deref().unwrap_or(source_overloads),
                    target.as_deref().unwrap_or(target_overloads),
                    None,
                    match_paramspecs,
                    CollectConstraints,
                );
            if has_bare_paramspec() {
                // A bare P can capture the whole generic signature, including its binders.
                return Ok(when.reduce_uncaptured_typevars(
                    db,
                    self.env,
                    self.inferable,
                    inferable,
                    self.constraints.budget,
                ));
            }
            // Matching `[T](x: T, y: T) -> T` against `Callable[Concatenate[int, P], R]`
            // gives `int <= T <= R`. Project out the local T to preserve `int <= R` for the
            // enclosing call. The parameter list captured by P still binds T for `y`.
            // TODO(#30566): If the enclosing call forwards arguments through `P`, defer
            // projection until those arguments have also constrained `T`.
            let locals = inferable.difference(db, self.inferable);
            return Ok(when.reduce_inferable(db, self.env, self.constraints, locals, inferable));
        }
        self.check_callable_overloads(
            db,
            source_overloads,
            target_overloads,
            source_hint,
            match_paramspecs,
            goal,
        )
    }

    fn check_callable_overloads<G: ConstraintGoal<'db, 'c>>(
        &self,
        db: &'db dyn Db,
        source_overloads: &[Signature<'db>],
        target_overloads: &[Signature<'db>],
        source_hint: Option<usize>,
        match_paramspecs: bool,
        goal: G,
    ) -> Result<ConstraintSet<'db, 'c>, G::Break> {
        if match_paramspecs {
            if let ([source], [target]) = (source_overloads, target_overloads) {
                return Ok(self.check_signature_pair_inner(db, source, target));
            }

            // TODO: Oof, maybe ParamSpec needs to live at CallableSignature, not Signature?
            let source_is_single_paramspec =
                CallableSignature::signatures_is_single_paramspec(source_overloads);
            let target_is_single_paramspec =
                CallableSignature::signatures_is_single_paramspec(target_overloads);

            let capture_parameters = |signature: &Signature<'db>| {
                Signature::new_generic(
                    signature.generic_context,
                    signature.parameters().clone(),
                    Type::unknown(),
                )
                .with_source_overload_index(signature.source_overload_index())
            };

            // TODO: Adding proper support for overloads with ParamSpec will likely require some
            // changes here.

            // Here a ParamSpec binds the whole overload set.
            match (source_is_single_paramspec, target_is_single_paramspec) {
                (Some((source_tvar, source_signature)), None) if target_overloads.len() > 1 => {
                    let upper = Type::Callable(CallableType::paramspec_value_from_signatures(
                        db,
                        CallableSignature::from_overloads(
                            target_overloads.iter().map(capture_parameters),
                        ),
                    ));
                    let param_spec_matches =
                        self.check_type_pair(db, Type::TypeVar(source_tvar), upper);
                    let return_types_match = || {
                        // TODO: Similar to how we do this for unions, we should collect error
                        // context for all elements and report it if *all* checks fail.
                        self.without_context_collection(|| {
                            target_overloads.iter().when_any(
                                db,
                                self.constraints,
                                |target_signature| {
                                    self.check_signature_return_pair(
                                        db,
                                        source_signature,
                                        target_signature,
                                    )
                                },
                            )
                        })
                    };
                    return Ok(param_spec_matches.and(db, self.constraints, return_types_match));
                }

                (None, Some((target_tvar, target_signature))) if source_overloads.len() > 1 => {
                    // TODO: Ideally, the constraint solver should use the return type constraint
                    // to remove unmatched overloads from the `ParamSpec` specialization instead
                    // of filtering them here.
                    let mut matching = SmallVec::<[Signature<'db>; 1]>::new();
                    for signature in source_overloads {
                        let returns = self.without_context_collection(|| {
                            self.check_signature_return_pair(db, signature, target_signature)
                        });
                        let Ok(never) = self.try_is_never_satisfied(db, returns) else {
                            return Ok(ConstraintSet::BudgetExceeded);
                        };
                        if !never {
                            matching.push(capture_parameters(signature));
                        }
                    }
                    let lower = Type::Callable(CallableType::paramspec_value_from_signatures(
                        db,
                        CallableSignature::from_overloads(matching),
                    ));
                    let param_spec_matches =
                        self.check_type_pair(db, lower, Type::TypeVar(target_tvar));
                    let return_types_match = || {
                        // TODO: Similar to how we do this for unions, we should collect error
                        // context for all elements and report it if *all* checks fail.
                        self.without_context_collection(|| {
                            source_overloads.iter().when_any(
                                db,
                                self.constraints,
                                |source_signature| {
                                    self.check_paramspec_return_pair(
                                        db,
                                        source_signature,
                                        target_signature,
                                    )
                                },
                            )
                        })
                    };
                    return Ok(param_spec_matches.and(db, self.constraints, return_types_match));
                }

                _ => {}
            }
        }

        Ok(match (source_overloads, target_overloads) {
            ([source_signature], [target_signature]) => {
                // Base case: both callable types contain a single signature.
                self.check_signature_pair(db, source_signature, target_signature)
            }

            (_, [target_signature]) => {
                self.check_overloaded_source(db, source_overloads, target_signature, source_hint)
            }

            // Each target overload must match at least one source signature.
            (_, _) => {
                let same_length = source_overloads.len() == target_overloads.len();
                return goal.when_all(
                    db,
                    self.constraints,
                    target_overloads.iter().enumerate(),
                    |(index, target_signature)| {
                        let Ok(when) = self.query_callable_signatures(
                            db,
                            source_overloads,
                            std::slice::from_ref(target_signature),
                            same_length.then_some(index),
                            CollectConstraints,
                        );
                        when
                    },
                );
            }
        })
    }

    fn check_overloaded_source(
        &self,
        db: &'db dyn Db,
        source_overloads: &[Signature<'db>],
        target_signature: &Signature<'db>,
        source_hint: Option<usize>,
    ) -> ConstraintSet<'db, 'c> {
        let target = std::slice::from_ref(target_signature);
        // Substituting a type variable in a captured ParamSpec can change just one of its
        // overloads. For each unchanged signature, try its counterpart first. An unconditional
        // match satisfies the disjunction on its own.
        let mut checked = None;
        if let Some(index) = source_hint
            && target_signature.is_paramspec_value()
            && target_signature.parameters().as_paramspec().is_none()
            && source_overloads[index] == *target_signature
        {
            let when = self.without_context_collection(|| {
                self.check_callable_signature_pair_inner(db, target, target)
            });
            if when.is_trivially_always_satisfied() {
                return when;
            }
            // Combine conditional matches in their original source order.
            checked = Some((index, when));
        }

        if let Some(aggregate_relation) =
            self.try_unary_overload_aggregate_relation(db, source_overloads, target_signature)
        {
            return aggregate_relation;
        }

        // TODO: Similar to how we do this for unions, we should collect error
        // context for all elements and report it if *all* checks fail.
        self.without_context_collection(|| {
            source_overloads.iter().enumerate().when_any(
                db,
                self.constraints,
                |(index, source_signature)| {
                    if let Some((position, when)) = checked
                        && index == position
                    {
                        return when;
                    }
                    self.check_callable_signature_pair_inner(
                        db,
                        std::slice::from_ref(source_signature),
                        target,
                    )
                },
            )
        })
    }

    /// Implementation of subtyping and assignability for signature.
    fn check_signature_pair(
        &self,
        db: &'db dyn Db,
        source: &Signature<'db>,
        target: &Signature<'db>,
    ) -> ConstraintSet<'db, 'c> {
        let may_contain_typevars = |signature: &Signature<'db>| {
            signature.generic_context.is_some()
                || signature.receiver_constraints().is_some()
                || std::iter::once(signature.return_ty)
                    .chain(signature.parameters.iter().map(Parameter::annotated_type))
                    .any(|ty| {
                        // Aliases and recursive types can hide typevars. Avoid expanding them just
                        // to decide whether to take a fast path.
                        any_over_type(db, self.env, ty, false, |ty| {
                            matches!(
                                ty,
                                Type::TypeVar(_) | Type::TypeAlias(_) | Type::Recursive(_)
                            )
                        })
                    })
        };

        // Fast path: If the source is the bottom signature or the target is the top signature,
        // assignability holds no matter what, and we can return without spending the time matching
        // parameter lists. However, the opposite signature's typevars still need inference
        // bounds: even `Never ≤ T` or `T ≤ object` can determine an inferred type.
        if (source.is_bottom() && !may_contain_typevars(target))
            || (target.is_top() && !may_contain_typevars(source))
        {
            return self.always();
        }

        let env = self.env;
        let signature_context =
            |signature: &Signature<'db>| signature.local_generic_context(self.typevar_evaluation);
        // One type is redundant with another only if whatever is done with the second can be done
        // with the first, so a generic target has to be covered for every specialization of it:
        // in `((int) -> int) | ([T](T) -> int)`, the first member still rejects a `str`.
        //
        // TODO: This holds in two more cases, where the target's type variables stay inferable for
        // now. One is a `ParamSpec` that captures the target, whose parameters are solved through
        // them. The other is a target whose receiver restricts them, as in `def m[T](self: T)`,
        // which has to be covered only for the specializations that take the receiver.
        let covers_every_specialization = matches!(self.relation, TypeRelation::Redundancy { .. })
            && !self.compares_parameter_lists
            && target.receiver_constraints().is_none()
            && source
                .parameters
                .as_paramspec_with_prefix_and_suffix()
                .is_none();

        // If either signature is generic, freshen that signature's typevars before considering
        // them inferable for this relation. The relation only needs to find one specialization of
        // each generic callable that causes the check to succeed, but those callable-local
        // specializations must not collide with any same-source typevars in the other signature.
        let freshened_source;
        let source = if (covers_every_specialization
            || signature_context(source) != signature_context(target))
            && let Some(generic_context) = signature_context(source)
            && let Some(delta) =
                freshening_delta(db, target.types_for_freshening(db), generic_context)
        {
            if delta > MAX_TYPEVAR_FRESHNESS_DELTA {
                return self.diverged_signature_pair();
            }
            freshened_source = source.freshen_bound_typevars(db, env, delta);
            &freshened_source
        } else {
            source
        };

        let freshened_target;
        let target = if let Some(generic_context) = signature_context(target)
            && let Some(delta) =
                freshening_delta(db, source.types_for_freshening(db), generic_context)
        {
            if delta > MAX_TYPEVAR_FRESHNESS_DELTA {
                return self.diverged_signature_pair();
            }
            freshened_target = target.freshen_bound_typevars(db, env, delta);
            &freshened_target
        } else {
            target
        };

        let signature_typevars = |signature: &Signature<'db>| {
            signature_context(signature)
                .map_or(TypeVarSet::None, |context| context.inferable_typevars(db))
        };
        let source_inferable = signature_typevars(source);
        let target_inferable = if covers_every_specialization {
            TypeVarSet::None
        } else {
            signature_typevars(target)
        };
        let signature_inferable = source_inferable.merge(db, target_inferable);

        let inferable = self.inferable.merge(db, signature_inferable);

        // `inner` will create a constraint set that references these newly inferable typevars.
        let mut checker = self.with_inferable_typevars(inferable);
        // Only the parameter lists themselves are being compared as such, not the signatures
        // nested in them.
        checker.compares_parameter_lists = false;
        // Preserve receiver typevar constraints until the complete signature relation is solved.
        if [source, target].iter().any(|signature| {
            signature
                .receiver_constraints()
                .is_some_and(|constraints| constraints.requires_lazy_evaluation(db, &checker))
        }) {
            checker.typevar_evaluation = if covers_every_specialization
                || self.is_eager_assignability()
                || self.typevar_evaluation == TypeVarEvaluation::LazyWithEagerBounds
            {
                TypeVarEvaluation::LazyWithEagerBounds
            } else {
                TypeVarEvaluation::Lazy
            };
        } else if covers_every_specialization && source_inferable != TypeVarSet::None {
            // `[T](T) -> T` covers `[U](U) -> U` by solving `T` to the fixed `U`, which takes both
            // ends of `T`. `[T: int](T) -> T` does not, as `U` need not be an `int`.
            checker.typevar_evaluation = TypeVarEvaluation::LazyWithEagerBounds;
        }
        let check_parameters_and_return = || {
            let result = checker.check_signature_pair_inner(db, source, target);
            if matches!(checker.relation, TypeRelation::Redundancy { .. })
                && source.parameters.is_gradual()
                && target.parameters.is_gradual()
            {
                // Unrestricted tails tell us which calls each union member accepts. Also compare
                // the fixed parameters alone: a zero-argument function can implement `(...)`
                // but cannot implement `(str, /, ...)`.
                let fixed = |signature: &Signature<'db>| {
                    signature
                        .clone()
                        .with_parameters(signature.parameters.without_variadics())
                };
                return result.and(db, checker.constraints, || {
                    checker.check_signature_pair_inner(db, &fixed(source), &fixed(target))
                });
            }
            if matches!(
                checker.typevar_evaluation,
                TypeVarEvaluation::Lazy | TypeVarEvaluation::LazyWithEagerBounds
            ) && target.parameters.is_gradual()
                && !source.parameters.is_top()
                && try_constraint!(checker.try_is_never_satisfied(db, result))
            {
                // Preserve return-type inference for an incompatible object-variadic callback.
                // A compatible prefix contributes its own inference bounds in the comparison above.
                let parameters = source.parameters.expand_starred_variadic_annotations(db);
                if parameters.has_unrestricted_variadics(db) {
                    return checker.check_signature_return_pair(db, source, target);
                }
            }
            result
        };
        let when = checker.with_signature_recursion_guard(source, target, || {
            // A target that permits no calls imposes no receiver requirements. Still compare
            // return types so that their constraints contribute to inference.
            if target.parameters.is_fully_top() {
                return check_parameters_and_return();
            }

            source
                .receiver_constraints_when_satisfied(db, &checker)
                .and(db, self.constraints, || {
                    // Once its receiver is eligible, a source accepting every argument list
                    // accepts every call permitted by the target, regardless of the target's
                    // receiver restriction. Parameter and return types still contribute
                    // inference bounds.
                    if source.parameters.is_bottom() {
                        return check_parameters_and_return();
                    }

                    target
                        .receiver_constraints_when_satisfied(db, &checker)
                        .and(db, self.constraints, check_parameters_and_return)
                        .and(db, self.constraints, || {
                            checker.check_initialising_defaults(db, source, target)
                        })
                })
        });

        // But the caller does not need to consider those extra typevars. Whatever constraint set
        // we produce, we reduce it back down to the inferable set that the caller asked about.
        // If we introduced new inferable typevars, those will be existentially quantified away
        // before returning.
        when.reduce_inferable(db, env, self.constraints, signature_inferable, inferable)
    }

    fn with_signature_recursion_guard(
        &self,
        source: &Signature<'db>,
        target: &Signature<'db>,
        work: impl FnOnce() -> ConstraintSet<'db, 'c>,
    ) -> ConstraintSet<'db, 'c> {
        let Some(key) = SignatureRelationKey::from_signatures(
            source,
            target,
            self.relation,
            self.typevar_evaluation,
        ) else {
            return work();
        };

        // Signature recursion through recursive protocols is coinductive in the same way as
        // recursive type-relation checks: if checking this signature pair asks for the same
        // declaration pair again, the inner obligation is the assumption currently being proved.
        // Use `always` as the cycle value so valid fixed points can close; any real mismatch in
        // the finite layer still bubbles out of `work`, because only exact active revisits take
        // this branch and the result is not memoized.
        self.visitors.signatures.visit(&key, || self.always(), work)
    }

    /// basedpython: relates two parameter lists, one of which has a variadic parameter taking
    /// whole repetitions, through the tuples of positional arguments they accept.
    ///
    /// Parameters are contravariant, so every call the target accepts the source must accept
    /// too, which is exactly the tuple relation between the two argument tuples.
    fn check_positional_call_tuples(
        &self,
        db: &'db dyn Db,
        source: &Parameters<'db>,
        target: &Parameters<'db>,
    ) -> ConstraintSet<'db, 'c> {
        let (Some(source_tuple), Some(target_tuple)) = (
            positional_call_tuple(db, self.env, source, ParametersSide::Source),
            positional_call_tuple(db, self.env, target, ParametersSide::Target),
        ) else {
            return self.never();
        };
        self.check_tuple_spec_pair(db, &target_tuple, &source_tuple)
    }

    /// basedpython: whether `source` establishes everything `target` asserts.
    ///
    /// an assertion narrows its place once the call returns, so a caller calling through `target`
    /// relies on each place it names being narrowed at least that far. the function actually
    /// called has to assert something about the same argument, and what it establishes there —
    /// every assertion it makes about it at once — has to be the narrower type
    fn check_assertion_pair(
        &self,
        db: &'db dyn Db,
        source: &Signature<'db>,
        target: &Signature<'db>,
    ) -> ConstraintSet<'db, 'c> {
        let env = self.env;
        if target.deferred_assertions.is_none()
            && !target
                .narrowing_guards
                .iter()
                .any(|guard| guard.kind.is_assertion())
        {
            return self.always();
        }
        let target_guards = target.all_narrowing_guards(db);
        let source_guards = source.all_narrowing_guards(db);
        let mut result = self.always();
        for target_guard in target_guards.iter() {
            let Some(asserted) = target_guard.kind.asserted_type(db, env) else {
                continue;
            };
            let place = target.guarded_argument(target_guard);
            let matching: Vec<&NarrowingGuard<'db>> = source_guards
                .iter()
                .filter(|source_guard| {
                    source_guard.kind.is_assertion()
                        && place.is_narrowed_by(&source.guarded_argument(source_guard))
                })
                .collect();
            let established = matching
                .iter()
                .filter_map(|source_guard| source_guard.kind.asserted_type(db, env))
                .reduce(|left, right| IntersectionType::from_two_elements(db, env, left, right));
            let holds = established.is_some_and(|established| {
                !result
                    .intersect(
                        db,
                        self.constraints,
                        self.check_type_pair(db, established, asserted),
                    )
                    .is_never_satisfied(db, env, self.inferable)
            });
            if !holds {
                if let Some(context) = self.report_context() {
                    context.push(ErrorContext::WeakerAssertion {
                        place: place.to_string(),
                        source: matching
                            .iter()
                            .filter_map(|source_guard| source_guard.kind.assertion_claim(db, env))
                            .collect(),
                        target: target_guard
                            .kind
                            .assertion_claim(db, env)
                            .unwrap_or_default(),
                    });
                }
                return self.never();
            }
        }
        result
    }

    /// basedpython: whether `source` narrows everything `target`'s predicates narrow.
    ///
    /// a predicate about any place but the one a `TypeIs` narrows returns a `bool`, so its return
    /// type says nothing about it. a caller calling through `target` narrows each place it names
    /// where the call is truthy, and where it is falsy, so the function actually called has to
    /// narrow the same argument at least as far on each side: by a predicate of its own, recovered
    /// or written as `-> place is M else ...`, or by the `TypeIs` or `TypeGuard` it returns
    fn check_predicate_pair(
        &self,
        db: &'db dyn Db,
        source: &Signature<'db>,
        target: &Signature<'db>,
    ) -> ConstraintSet<'db, 'c> {
        let env = self.env;
        // a `TypeIs` about the first argument, or a `TypeGuard`, is compared as a return type
        let place_type_is = target.place_type_is(db);
        if place_type_is.is_none()
            && matches!(target.return_ty, Type::TypeIs(_) | Type::TypeGuard(_))
        {
            return self.always();
        }
        let mut target_claims: Vec<_> = target
            .narrowing_guards
            .iter()
            .filter_map(|guard| {
                let (positive, negative) = guard.kind.outcome_narrowing(db, env)?;
                Some((target.guarded_argument(guard), positive, negative))
            })
            .collect();
        if let Some((guard, narrowed)) = place_type_is {
            target_claims.push((
                target.guarded_argument(guard),
                Some(narrowed),
                Some(narrowed.negate(db, env)),
            ));
        }
        if target_claims.is_empty() {
            return self.always();
        }

        let mut source_claims: Vec<_> = source
            .narrowing_guards
            .iter()
            .filter_map(|guard| {
                let (positive, negative) = guard.kind.outcome_narrowing(db, env)?;
                Some((source.guarded_argument(guard), positive, negative))
            })
            .collect();
        match source.return_ty {
            Type::TypeIs(type_is) if type_is.place_info(db).is_none() => {
                if let Some(argument) = source.narrowed_argument() {
                    let narrowed = type_is.type_argument(db);
                    source_claims.push((argument, Some(narrowed), Some(narrowed.negate(db, env))));
                }
            }
            Type::TypeGuard(type_guard) if type_guard.place_info(db).is_none() => {
                if let Some(argument) = source.narrowed_argument() {
                    source_claims.push((argument, Some(type_guard.return_type(db)), None));
                }
            }
            _ => {}
        }

        // a side the function never returns on is one it says nothing false about: a function
        // that only returns `False` narrows whatever its truthy side is said to
        let truthiness = source.return_ty.bool(db, env);
        let mut result = self.always();
        for (place, target_positive, target_negative) in target_claims {
            let matching: Vec<_> = source_claims
                .iter()
                .filter(|(source_place, ..)| place.is_narrowed_by(source_place))
                .collect();
            for (truthy, target_side) in [(true, target_positive), (false, target_negative)] {
                let Some(target_side) = target_side else {
                    continue;
                };
                let reachable = if truthy {
                    truthiness.may_be_true()
                } else {
                    truthiness.may_be_false()
                };
                if !reachable {
                    continue;
                }
                let established = matching
                    .iter()
                    .filter_map(
                        |(_, positive, negative)| if truthy { *positive } else { *negative },
                    )
                    .reduce(|left, right| {
                        IntersectionType::from_two_elements(db, env, left, right)
                    });
                let holds = established.is_some_and(|established| {
                    !result
                        .intersect(
                            db,
                            self.constraints,
                            self.check_type_pair(db, established, target_side),
                        )
                        .is_never_satisfied(db, env, self.inferable)
                });
                if !holds {
                    if let Some(context) = self.report_context() {
                        context.push(ErrorContext::WeakerPredicate {
                            place: place.to_string(),
                            truthy,
                            source: established,
                            target: target_side,
                        });
                    }
                    return self.never();
                }
            }
        }
        result
    }

    fn check_paramspec_equivalence(
        &self,
        db: &'db dyn Db,
        source: BoundTypeVarInstance<'db>,
        target: BoundTypeVarInstance<'db>,
    ) -> ConstraintSet<'db, 'c> {
        // basedpython: a keyword-variadic pack holds only keyword-only parameters, which a
        // `ParamSpec` in general does not, so the two are the same only when the `ParamSpec` is
        // solved to the pack
        if source.is_keyword_variadic(db) != target.is_keyword_variadic(db) {
            let (paramspec, pack) = if source.is_keyword_variadic(db) {
                (target, source)
            } else {
                (source, target)
            };
            if !paramspec.is_inferable(db, self.inferable) {
                // a pack being solved from a fixed `ParamSpec` takes what a keyword call reaches
                // of it, which is nothing that is known
                if pack == target && pack.is_inferable(db, self.inferable) {
                    return self.check_type_pair(db, Type::TypeVar(source), Type::TypeVar(target));
                }
                return self.never();
            }
            return ConstraintSet::constrain_typevar_equivalence_bound(
                db,
                self.env,
                self.constraints,
                self.provenance,
                self.inferable,
                paramspec,
                Type::TypeVar(pack),
            );
        }
        let (subject, bound) = if source.is_inferable(db, self.inferable) {
            (source, target)
        } else if target.is_inferable(db, self.inferable) {
            (target, source)
        } else {
            return self.when(source.is_same_typevar_as(db, target));
        };
        ConstraintSet::constrain_typevar_equivalence_bound(
            db,
            self.env,
            self.constraints,
            self.provenance,
            self.inferable,
            subject,
            Type::TypeVar(bound),
        )
    }

    /// basedpython: whether a call through `source` raises no more than `target` allows.
    ///
    /// Only a callable type's written clause bounds what may be raised. A function compared
    /// with another function is not bounded here: an override raising more than its base is
    /// `override-raise`, a lint of its own that a project can turn off. A source whose set is
    /// not known — a callable type written without a clause, or a function from a stub
    /// without one — raises something unknown, which satisfies any clause and solves a type
    /// parameter in one to `Unknown`. A target whose clause names a type parameter is related
    /// like any other type, which is how a call solves it from the function it is passed.
    fn check_raises_pair(
        &self,
        db: &'db dyn Db,
        source: &Signature<'db>,
        target: &Signature<'db>,
    ) -> ConstraintSet<'db, 'c> {
        let env = self.env;
        let SignatureRaises::Clause(allowed) = target.raises else {
            return self.always();
        };
        if allowed.is_dynamic() {
            return self.always();
        }
        let typevars = std::cell::RefCell::new(Vec::new());
        any_over_type(db, env, allowed, false, |ty| {
            if let Type::TypeVar(typevar) = ty
                && !typevars.borrow().contains(&typevar)
            {
                typevars.borrow_mut().push(typevar);
            }
            false
        });
        let typevars = typevars.into_inner();
        let Some(raised) = source.raises.resolve(db, env) else {
            // nothing is known of what the source raises or swallows, so every type parameter
            // the clause names, its `Yield` member's included, stands for something unknown
            return typevars
                .into_iter()
                .fold(self.always(), |mut result, typevar| {
                    result.intersect(
                        db,
                        self.constraints,
                        self.check_type_pair(db, Type::unknown(), Type::TypeVar(typevar)),
                    )
                });
        };
        if !typevars.is_empty() {
            // `raise ValueError` raises exactly a `ValueError`, which is what lets a handler
            // naming an unrelated class be known not to catch it. a type parameter solved from
            // the set is promoted like one solved from an argument, as `f(ValueError())` solves
            // `T` to `ValueError`
            let raised = crate::types::exceptions::without_exactness(db, env, raised);
            return self.check_type_pair(db, raised, allowed);
        }
        if crate::types::exceptions::set_is_within(db, env, raised, allowed) {
            self.always()
        } else {
            self.never()
        }
    }

    fn check_signature_return_pair(
        &self,
        db: &'db dyn Db,
        source: &Signature<'db>,
        target: &Signature<'db>,
    ) -> ConstraintSet<'db, 'c> {
        if source.is_paramspec_value() || target.is_paramspec_value() {
            self.always()
        } else if target.place_type_is(db).is_some()
            && !matches!(source.return_ty, Type::TypeIs(_) | Type::TypeGuard(_))
        {
            // basedpython: a `TypeIs` about a place other than the first argument is a `bool` that
            // narrows that place, which `check_predicate_pair` compares
            self.check_type_pair(
                db,
                source.return_ty,
                KnownClass::Bool.to_instance(db, self.env),
            )
        } else {
            self.check_type_pair(db, source.return_ty, target.return_ty)
        }
    }

    /// When comparing `list[S] -> list[S | T]` to `list[L] -> list[L]`,
    /// the parameter check requires `L ≤ S`, which implies `L ≤ S | T`.
    /// Only `S | T ≤ L` remains to check for the invariant return. This
    /// avoids choosing between `S` and `T` independently for every member of `L`.
    fn simplify_invariant_return(
        &self,
        db: &'db dyn Db,
        source: &Signature<'db>,
        target: &Signature<'db>,
    ) -> Option<(Type<'db>, Type<'db>)> {
        let context = source.generic_context?;
        let input = source.single_required_positional_parameter_type()?;
        let expected = target.single_required_positional_parameter_type()?;
        if self.typevar_evaluation != TypeVarEvaluation::Lazy
            || !self.relation.is_assignability()
            || expected.resolve_type_alias(db) != target.return_ty.resolve_type_alias(db)
        {
            return None;
        }
        let argument = |ty: Type<'db>| {
            let instance = ty.resolve_type_alias(db).as_nominal_instance()?;
            let alias = instance.class(db, self.env).into_generic_alias()?;
            let args = alias.specialization(db);
            let &[arg] = args.types(db) else { return None };
            (!instance.inherits_from_explicit_any() && args.materialization_kind(db).is_none())
                .then_some((alias.origin(db), arg))
        };
        let (class, parameter) = argument(input)?;
        let (return_class, output) = argument(source.return_ty)?;
        let (target_class, expected) = argument(expected)?;
        let slot = class.generic_context(db)?.variables(db).next()?;
        (class == target_class
            && class == return_class
            && context.contains(db, parameter.as_typevar()?.identity(db))
            && expected.resolve_type_alias(db).is_union()
            && output.as_union()?.elements(db).contains(&parameter)
            && slot.variance(db) == TypeVarVariance::Invariant)
            .then_some((output, expected))
    }

    fn check_paramspec_return_pair(
        &self,
        db: &'db dyn Db,
        source: &Signature<'db>,
        target: &Signature<'db>,
    ) -> ConstraintSet<'db, 'c> {
        if source.is_paramspec_value() || target.is_paramspec_value() {
            return self.always();
        }

        let target = target.return_ty;
        if self.relation.is_assignability()
            && self.typevar_evaluation.is_lazy()
            && target.resolve_type_alias(db).is_dynamic()
            && let Type::TypeVar(typevar) = source.return_ty.resolve_type_alias(db)
            && source.parameters().iter().any(|parameter| {
                any_over_type(db, self.env, parameter.annotated_type(), false, |ty| {
                    matches!(ty, Type::TypeVar(other) if other.is_same_typevar_as(db, typevar))
                })
            })
        {
            // Comparing the generic callable `(value: T) -> T` against the declared type
            // `Callable[P, Any]` contributes the constraint `T <= Any`, despite the gradual return
            // type not constraining the callable-scoped type variable, so we ignore the constraints
            // in this case.
            //
            // TODO: Remove this special case once `ParamSpec` inference correctly handles captured
            // type variables when solving return-type constraints.
            self.always()
        } else {
            self.check_type_pair(db, source.return_ty, target)
        }
    }

    /// basedpython: relates the defaults of `source` to `target` wherever a call to `target` can
    /// leave the parameter out, so that the call falls back on the default `source` runs with
    ///
    /// a parameter every call to `target` supplies never falls back on its default. otherwise:
    ///
    /// - when `target` declares the very same default, a call through `target` already checks it
    ///   against the specialization that call settles on, so it asks nothing more of `source`
    /// - when `target`'s own default initialises a type variable, a caller of `target` solved the
    ///   call from that default, so the default `source` runs with has to be a value the target's
    ///   default describes: an override of `def m[T](self, t: T = 1) -> T` can't default to `"a"`
    /// - when `source`'s default initialises a type variable of `source`, it constrains that type
    ///   variable as an argument would: `def f[T](t: T = 1) -> T` is a `() -> int` but not a
    ///   `() -> str`
    ///
    /// this runs once the parameter lists are known to line up, which is what lets a target
    /// parameter be matched to its source parameter by position or by name alone. a gradual
    /// target takes any call, and a `ParamSpec` target carries the source's parameters, defaults
    /// included, on to the calls made through it, so only a standard target is checked
    fn check_initialising_defaults(
        &self,
        db: &'db dyn Db,
        source: &Signature<'db>,
        target: &Signature<'db>,
    ) -> ConstraintSet<'db, 'c> {
        if !matches!(target.parameters().kind(), ParametersKind::Standard) {
            return self.always();
        }
        let target_parameters = target.parameters.expand_starred_variadic_annotations(db);
        let target_positional = target_parameters
            .iter()
            .filter(|parameter| parameter.is_positional())
            .collect::<SmallVec<[&Parameter<'db>; 4]>>();

        let mut result = self.always();
        let mut position = 0;
        for parameter in source.parameters() {
            let counterpart = if parameter.is_positional() {
                position += 1;
                target_positional.get(position - 1).copied()
            } else {
                None
            }
            .or_else(|| {
                let name = parameter.keyword_name()?;
                target_parameters
                    .iter()
                    .find(|candidate| candidate.keyword_name() == Some(name))
            });
            let Some(default) = parameter.default() else {
                continue;
            };
            let constraint = match counterpart {
                Some(counterpart) if !counterpart.has_default() => continue,
                Some(counterpart) if counterpart.default() == Some(default) => continue,
                counterpart => {
                    if let Some(promised) = counterpart
                        .and_then(|counterpart| counterpart.initialising_default_type(db))
                    {
                        // a placeholder says nothing about the value the source runs with
                        if parameter.is_placeholder_default(db) {
                            continue;
                        }
                        (default.ty(db), promised)
                    } else if let Some(initialising) = parameter.initialising_default_type(db) {
                        (initialising, parameter.annotated_type())
                    } else {
                        continue;
                    }
                }
            };
            result = result.and(db, self.constraints, || {
                self.check_type_pair(db, constraint.0, constraint.1)
            });
        }
        result
    }

    /// basedpython: relates `source` to `target` when either adds keyword-only parameters to a
    /// `ParamSpec`, `(**P, k: K) -> R`, and `None` when neither does
    ///
    /// each added parameter is related to the parameter of the other side that takes the same
    /// keyword, which it then stands for, and the two signatures are related without them, so
    /// that the `ParamSpec` is solved from, or compared with, what is left: `(x: int, *, k: K)`
    /// is a `(**P, k: K)` with `P` solved to `(x: int)`
    fn check_paramspec_suffix_pair(
        &self,
        db: &'db dyn Db,
        source: &Signature<'db>,
        target: &Signature<'db>,
    ) -> Option<ConstraintSet<'db, 'c>> {
        let source_suffix = source.parameters.as_paramspec_with_suffix();
        let target_suffix = target.parameters.as_paramspec_with_suffix();
        if source_suffix.is_none() && target_suffix.is_none() {
            return None;
        }
        let source_parameters = &source.parameters;
        let target_parameters = &target.parameters;
        let mut result = self.always();
        let mut source_removed = vec![false; source_parameters.len()];
        let mut target_removed = vec![false; target_parameters.len()];
        let missing = |index: usize, name: &Name| {
            if let Some(context) = self.report_context() {
                context.push(ErrorContext::MissingParameter {
                    parameter: ParameterDescription::new(index, Some(name)),
                });
            }
            self.never()
        };
        // the `**kwargs` a keyword no named parameter takes reaches, which a `ParamSpec`'s own
        // `**kwargs: P.kwargs` is not: what `P` takes is not known
        let open_keyword_variadic = |parameters: &Parameters<'db>| {
            parameters
                .keyword_variadic()
                .map(|(_, parameter)| parameter.annotated_type())
                .filter(|ty| {
                    !matches!(ty, Type::TypeVar(typevar) if typevar.paramspec_attr(db).is_some())
                })
        };

        // a `ParamSpec` being solved takes an added parameter the other side has no counterpart
        // for along with the rest, `P` in `(**P) -> R` from a `(**Q, k: K) -> R`
        let solves_pack = |parameters: &Parameters<'db>| {
            parameters
                .as_paramspec_with_prefix_and_suffix()
                .is_some_and(|(_, paramspec, _)| paramspec.is_inferable(db, self.inferable))
        };

        // every keyword a call through `target` passes to one of its added parameters reaches
        // the parameter of `source` that takes it
        for target_parameter in target_suffix.map_or(&[][..], |(_, _, suffix)| suffix) {
            let Some(name) = target_parameter.keyword_name() else {
                continue;
            };
            let Some((target_index, _)) = target_parameters.keyword_by_name(name) else {
                continue;
            };
            if let Some((source_index, source_parameter)) = source_parameters.keyword_by_name(name)
            {
                // a positional argument for a parameter after it would land on it
                if !source_parameter.is_keyword_only()
                    && source_parameters.as_slice()[source_index + 1..]
                        .iter()
                        .any(|later| later.is_positional() || later.is_variadic())
                {
                    return Some(self.never());
                }
                if target_parameter.has_default() && !source_parameter.has_default() {
                    return Some(self.never());
                }
                result.intersect(
                    db,
                    self.constraints,
                    self.check_type_pair(
                        db,
                        target_parameter.annotated_type(),
                        source_parameter.annotated_type(),
                    ),
                );
                source_removed[source_index] = true;
            } else if let Some(keyword_variadic) = open_keyword_variadic(source_parameters) {
                result.intersect(
                    db,
                    self.constraints,
                    self.check_type_pair(db, target_parameter.annotated_type(), keyword_variadic),
                );
            } else if solves_pack(source_parameters) {
                continue;
            } else if !source_parameters.is_gradual() {
                return Some(missing(target_index, name));
            }
            target_removed[target_index] = true;
        }

        // and a parameter `source` adds is passed by the keyword a parameter of `target` takes,
        // or is left out of every call through `target`
        for source_parameter in source_suffix.map_or(&[][..], |(_, _, suffix)| suffix) {
            let Some(name) = source_parameter.keyword_name() else {
                continue;
            };
            let Some((source_index, _)) = source_parameters.keyword_by_name(name) else {
                continue;
            };
            if source_removed[source_index] {
                continue;
            }
            if let Some((target_index, target_parameter)) = target_parameters.keyword_by_name(name)
            {
                // a call through `target` may pass it positionally, which `source` can't take
                if !target_parameter.is_keyword_only()
                    || (target_parameter.has_default() && !source_parameter.has_default())
                {
                    return Some(self.never());
                }
                result.intersect(
                    db,
                    self.constraints,
                    self.check_type_pair(
                        db,
                        target_parameter.annotated_type(),
                        source_parameter.annotated_type(),
                    ),
                );
                target_removed[target_index] = true;
            } else if solves_pack(target_parameters) {
                continue;
            } else if target_parameters.is_gradual() {
            } else if source_parameter.has_default() {
                if let Some(keyword_variadic) = open_keyword_variadic(target_parameters) {
                    result.intersect(
                        db,
                        self.constraints,
                        self.check_type_pair(
                            db,
                            keyword_variadic,
                            source_parameter.annotated_type(),
                        ),
                    );
                }
            } else {
                return Some(missing(source_index, name));
            }
            source_removed[source_index] = true;
        }
        if !source_removed.contains(&true) && !target_removed.contains(&true) {
            return None;
        }
        if try_constraint!(self.try_is_never_satisfied(db, result)) {
            return Some(result);
        }

        let without = |parameters: &Parameters<'db>, removed: &[bool]| {
            parameters.with_transformed_parameters(
                parameters
                    .iter()
                    .zip(removed)
                    .filter(|(_, removed)| !**removed)
                    .map(|(parameter, _)| parameter.clone()),
            )
        };
        let source = source
            .clone()
            .with_parameters(without(source_parameters, &source_removed));
        let target = target
            .clone()
            .with_parameters(without(target_parameters, &target_removed));
        Some(result.and(db, self.constraints, || {
            self.check_signature_pair_inner(db, &source, &target)
        }))
    }

    fn check_signature_pair_inner(
        &self,
        db: &'db dyn Db,
        source: &Signature<'db>,
        target: &Signature<'db>,
    ) -> ConstraintSet<'db, 'c> {
        if let Some(result) = self.check_paramspec_suffix_pair(db, source, target) {
            return result;
        }
        self.check_parameter_lists_pair(db, source, target)
    }

    /// relates `source` to `target` by their parameter lists and return types
    fn check_parameter_lists_pair(
        &self,
        db: &'db dyn Db,
        source: &Signature<'db>,
        target: &Signature<'db>,
    ) -> ConstraintSet<'db, 'c> {
        /// A helper struct to zip two slices of parameters together that provides control over the
        /// two iterators individually. It also keeps track of the current parameter in each
        /// iterator.
        struct ParametersZip<'a, 'db> {
            current_source: Option<&'a Parameter<'db>>,
            current_target: Option<&'a Parameter<'db>>,
            source_iter: Iter<'a, Parameter<'db>>,
            target_iter: Iter<'a, Parameter<'db>>,
        }

        impl<'a, 'db> ParametersZip<'a, 'db> {
            /// Move to the next parameter in both the `source` and `target` parameter iterators,
            /// [`None`] if both iterators are exhausted.
            fn next(&mut self) -> Option<EitherOrBoth<&'a Parameter<'db>, &'a Parameter<'db>>> {
                match (self.next_source(), self.next_target()) {
                    (Some(source_param), Some(target_param)) => {
                        Some(EitherOrBoth::Both(source_param, target_param))
                    }
                    (Some(source_param), None) => Some(EitherOrBoth::Left(source_param)),
                    (None, Some(target_param)) => Some(EitherOrBoth::Right(target_param)),
                    (None, None) => None,
                }
            }

            /// Move to the next target parameter while reusing the current source parameter.
            fn next_reusing_source(
                &mut self,
            ) -> Option<EitherOrBoth<&'a Parameter<'db>, &'a Parameter<'db>>> {
                match (self.current_source, self.next_target()) {
                    (Some(source_param), Some(target_param)) => {
                        Some(EitherOrBoth::Both(source_param, target_param))
                    }
                    (Some(source_param), None) => Some(EitherOrBoth::Left(source_param)),
                    (None, Some(target_param)) => Some(EitherOrBoth::Right(target_param)),
                    (None, None) => None,
                }
            }

            /// Move to the next parameter in the `source` parameter iterator, [`None`] if the
            /// iterator is exhausted.
            fn next_source(&mut self) -> Option<&'a Parameter<'db>> {
                self.current_source = self.source_iter.next();
                self.current_source
            }

            /// Move to the next parameter in the `target` parameter iterator, [`None`] if the
            /// iterator is exhausted.
            fn next_target(&mut self) -> Option<&'a Parameter<'db>> {
                self.current_target = self.target_iter.next();
                self.current_target
            }

            /// Peek at the next parameter in the `target` parameter iterator without consuming it.
            fn peek_target(&mut self) -> Option<&'a Parameter<'db>> {
                self.target_iter.clone().next()
            }

            /// Consumes the `ParametersZip` and returns a two-element tuple containing the
            /// remaining parameters in the `source` and `target` iterators respectively.
            ///
            /// The returned iterators starts with the current parameter, if any, followed by the
            /// remaining parameters in the respective iterators.
            fn into_remaining(
                self,
            ) -> (
                impl Iterator<Item = &'a Parameter<'db>>,
                impl Iterator<Item = &'a Parameter<'db>>,
            ) {
                (
                    self.current_source.into_iter().chain(self.source_iter),
                    self.current_target.into_iter().chain(self.target_iter),
                )
            }
        }

        let gradual_halves_filled;
        let target_as_written = if self.relation.is_assignability()
            && let Some(filled) =
                target
                    .parameters
                    .fill_gradual_halves(db, self.env, &source.parameters)
        {
            gradual_halves_filled = filled;
            &gradual_halves_filled
        } else {
            &target.parameters
        };
        let mut target_parameters = target_as_written
            .expand_starred_variadic_annotations(db)
            .with_keyword_pack_as_paramspec(db, self.inferable, None);
        let mut source_parameters = source
            .parameters
            .expand_starred_variadic_annotations(db)
            .with_keyword_pack_as_paramspec(db, self.inferable, Some(&target_parameters));

        // Expanding `*args: *tuple[*tuple[int, ...], str]` creates a synthetic positional `str`
        // parameter immediately after the variadic `int` parameter. Check whether either
        // signature contains such a positional suffix.
        let source_has_unpacked_suffix = source_parameters.variadic().is_some_and(|(index, _)| {
            source_parameters
                .get(index + 1)
                .is_some_and(Parameter::is_positional)
        });
        let target_has_unpacked_suffix = target_parameters.variadic().is_some_and(|(index, _)| {
            target_parameters
                .get(index + 1)
                .is_some_and(Parameter::is_positional)
        });

        // Gradual variadics and TypeVarTuples need their original suffix boundaries for
        // materialization and inference. Named source prefixes must also remain visible when a
        // target keyword could fill the same parameter.
        if let (Some((_, source_variadic)), Some((_, target_variadic))) =
            (source_parameters.variadic(), target_parameters.variadic())
            && !source_variadic.has_starred_annotation()
            && !target_variadic.has_starred_annotation()
            && source_variadic.annotated_type().resolve_type_alias(db)
                == target_variadic.annotated_type().resolve_type_alias(db)
            && !source_variadic
                .annotated_type()
                .resolve_type_alias(db)
                .is_dynamic()
            && source_parameters.positional().all(|source_parameter| {
                source_parameter.is_positional_only()
                    || source_parameter.name().is_none_or(|name| {
                        match target_parameters.keyword_by_name(name) {
                            Some((_, parameter)) => {
                                !parameter.is_keyword_only()
                                    || parameter.annotated_type().resolve_type_alias(db).is_never()
                            }
                            None => {
                                target_parameters
                                    .keyword_variadic()
                                    .is_none_or(|(_, parameter)| {
                                        parameter.annotated_type().resolve_type_alias(db).is_never()
                                    })
                            }
                        }
                    })
            })
        {
            source_parameters = source_parameters.with_homogeneous_variadic_suffix_in_prefix(db);
            target_parameters = target_parameters.with_homogeneous_variadic_suffix_in_prefix(db);
        }

        let target_typevartuple = target_parameters.variadic().and_then(|(index, parameter)| {
            if parameter.has_starred_annotation()
                && let Type::TypeVar(typevartuple) = parameter.annotated_type()
                && typevartuple.is_typevartuple(db)
                && self.collects(db, typevartuple)
            {
                Some((index, typevartuple))
            } else {
                None
            }
        });

        // Fast path: if the target accepts positional calls that the source cannot accept, reject
        // without checking return types or individual parameter types. The full parameter
        // comparison below reaches the same result, but only after doing work that is expensive for
        // large overload sets. An unpacked target TypeVarTuple bypasses this fast path so it can be
        // constrained from the source parameters.
        if source_parameters.is_standard()
            && target_parameters.is_standard()
            && source_parameters.variadic().is_none()
            && target_typevartuple.is_none()
        {
            let source_positional = source_parameters.positional().count();
            let target_positional = target_parameters.positional().count();
            let target_variadic = target_parameters.variadic();

            // A subdiagnostic telling the user that `source` is missing a `*args` parameter
            // is only guaranteed to be correct when `target` has a plain, open-ended variadic tail.
            // (Well: we might be able to do better here in the future, but we simplify the logic here
            // for now.)
            //
            // An unpacked annotation may represent a fixed-length tuple, and a variadic parameter
            // followed by positional parameters may represent an unpacked tuple with a required suffix
            // instead of an open-ended tail.
            let target_has_open_ended_variadic = || {
                target_variadic.is_some_and(|(index, parameter)| {
                    !parameter.has_starred_annotation()
                        && !target_parameters
                            .iter()
                            .skip(index)
                            .any(Parameter::is_positional)
                })
            };

            let target_accepts_extra_positionals = target_positional > source_positional
                || (target_variadic.is_some() && !target_parameters.has_empty_variadic(db));

            if target_accepts_extra_positionals {
                if let Some(context) = self.report_context()
                    && (target_positional > source_positional || target_has_open_ended_variadic())
                {
                    let error_context = if target_positional > source_positional {
                        let source_parameter_kind = source_parameters
                            .get(source_positional)
                            .map(Parameter::kind);

                        match source_parameter_kind {
                            Some(ParameterKind::KeywordOnly { name, .. }) => {
                                ErrorContext::ParameterMustAcceptPositionalArguments {
                                    name: name.clone(),
                                }
                            }
                            Some(ParameterKind::KeywordVariadic { .. }) | None => {
                                let parameter = target_parameters
                                    .get_positional(source_positional)
                                    .and_then(Parameter::name);
                                ErrorContext::MissingParameter {
                                    parameter: ParameterDescription::new(
                                        source_positional,
                                        parameter,
                                    ),
                                }
                            }
                            Some(
                                ParameterKind::PositionalOnly { .. }
                                | ParameterKind::PositionalOrKeyword { .. }
                                | ParameterKind::Variadic { .. },
                            ) => unreachable!(
                                "the first parameter after the positional prefix \
                                cannot be positional or variadic"
                            ),
                        }
                    } else {
                        ErrorContext::MissingVariadicPositionalParameter
                    };
                    context.push(error_context);
                }

                return self.never();
            }
        }

        let env = self.env;
        let mut result = self.always();

        // Avoid returning early after checking the return types in case there is a `ParamSpec` type
        // variable in either signature to ensure that the `ParamSpec` binding is still applied even
        // if the return types are incompatible.
        let return_type_constraints = if target_parameters.as_paramspec_with_prefix().is_some() {
            self.check_paramspec_return_pair(db, source, target)
        } else if !source.is_paramspec_value()
            && !target.is_paramspec_value()
            && let Some((output, expected)) = self.simplify_invariant_return(db, source, target)
        {
            self.check_type_pair(db, output, expected)
        } else {
            self.check_signature_return_pair(db, source, target)
        };
        result.intersect(db, self.constraints, return_type_constraints);
        let mut return_type_checks = !try_constraint!(self.try_is_never_satisfied(db, result));
        if let Some(context) = self.report_context()
            && !return_type_checks
        {
            context.push(ErrorContext::IncompatibleReturnTypes {
                source: source.return_ty,
                target: target.return_ty,
                source_definition: source.definition,
                target_definition: target.definition,
            });
        }

        // a `TypeIs` / `TypeGuard` is about one argument, so a caller narrowing the one `target`
        // names relies on `source` testing that same one
        if return_type_checks
            && let Some(target_narrows) = target.narrowed_argument()
            && let Some(source_narrows) = source.narrowed_argument()
            && !target_narrows.is_narrowed_by(&source_narrows)
        {
            if let Some(context) = self.report_context() {
                context.push(ErrorContext::NarrowsAnotherArgument {
                    source: source_narrows.to_string(),
                    target: target_narrows.to_string(),
                });
            }
            result.intersect(db, self.constraints, self.never());
            return_type_checks = false;
        }

        if return_type_checks {
            let assertions = self.check_assertion_pair(db, source, target);
            result.intersect(db, self.constraints, assertions);
            if try_constraint!(self.try_is_never_satisfied(db, result)) {
                return_type_checks = false;
            }
        }

        if return_type_checks {
            let predicates = self.check_predicate_pair(db, source, target);
            if result
                .intersect(db, self.constraints, predicates)
                .is_never_satisfied(db, env, self.inferable)
            {
                return_type_checks = false;
            }
        }

        if return_type_checks {
            let predicates = self.check_predicate_pair(db, source, target);
            if result
                .intersect(db, self.constraints, predicates)
                .is_never_satisfied(db, env, self.inferable)
            {
                return_type_checks = false;
            }
        }

        if return_type_checks {
            let raises = self.check_raises_pair(db, source, target);
            if result
                .intersect(db, self.constraints, raises)
                .is_never_satisfied(db, env, self.inferable)
            {
                if let Some(context) = self.report_context() {
                    context.push(ErrorContext::RaisesMore {
                        source: source
                            .raises
                            .resolve(db, env)
                            .map_or_else(Type::unknown, |set| {
                                crate::types::exceptions::as_written(db, env, set)
                            }),
                        target: target.raises.resolve(db, env).unwrap_or(Type::Never),
                    });
                }
                return_type_checks = false;
            }
        }

        // basedpython: a variadic parameter that takes whole repetitions of several types,
        // `*args: *((int, str) * int)`, cannot be written out as a list of parameters, so the two
        // signatures are compared through the tuples of positional arguments they accept.
        if !source_parameters.is_gradual()
            && !target_parameters.is_gradual()
            && (has_repeated_variadic(db, &source_parameters)
                || has_repeated_variadic(db, &target_parameters))
        {
            return result.and(db, self.constraints, || {
                self.check_positional_call_tuples(db, &source_parameters, &target_parameters)
            });
        }

        // Concrete target keywords can collide with a fixed source prefix even when the source
        // has a gradual or ParamSpec tail. Check them before those specialized paths can return.
        let mut keyword_collision_checks = true;
        let source_is_gradual = source_parameters.is_gradual();
        let target_is_gradual = target_parameters.is_gradual();
        // A bottom-materialized gradual tail accepts arbitrary positional and keyword arguments.
        // Its fixed parameters can bind the same calls as in the original signature.
        let match_variadic_prefix = source_is_gradual
            || target_is_gradual
            || source_parameters.has_unrestricted_variadics(db);
        // Top parameters after fixed ones are every list that starts with those, so the source has
        // to be one of them, whatever it goes on with.
        let target_is_top = target_parameters.is_top();
        let specialize_target_tail =
            target_is_top || target_is_gradual && self.relation.is_assignability();
        // Keep every fixed parameter for both keyword collisions and ordinary matching. A
        // gradual target can specialize its tail to the source's remaining parameters. Strict
        // subtyping must also hold when the tail accepts unrestricted arguments.
        let gradual_target = (target_is_top
            || target_is_gradual
                && !(specialize_target_tail && target_parameters.is_fully_gradual()))
        .then(|| {
            if specialize_target_tail {
                target_parameters.without_variadics()
            } else {
                target_parameters.with_unrestricted_variadics()
            }
        });
        if (target_parameters.is_standard()
            && (source_has_unpacked_suffix || target_has_unpacked_suffix || match_variadic_prefix))
            || gradual_target.is_some()
        {
            let target_parameters = gradual_target.as_ref().unwrap_or(&target_parameters);
            let target_variadic = target_parameters.variadic();
            let keyword_variadic = target_parameters.keyword_variadic();
            let positional_count = target_parameters.positional().count();
            let positional_limit = LazyCell::new(|| {
                let is_never = |parameter: &Parameter<'db>| {
                    parameter.annotated_type().resolve_type_alias(db).is_never()
                };
                if let Some(index) = target_parameters.positional().position(is_never) {
                    return Some(index);
                }
                // A `*args: Never` segment is empty, but its required suffix still binds.
                if target_variadic.is_some_and(|(_, variadic)| is_never(variadic)) {
                    return Some(
                        target_parameters
                            .iter()
                            .filter(|p| p.is_positional())
                            .count(),
                    );
                }
                None
            });
            // A target call can fill a source parameter positionally and also pass its name as a
            // keyword. A matching target prefix protects that name only when the same call must
            // already have filled the target parameter, including every prefix before a suffix.
            for (source_index, source_parameter) in source_parameters.positional().enumerate() {
                let Some(source_name) = source_parameter.keyword_name() else {
                    continue;
                };

                if target_variadic.is_none() && source_index >= positional_count {
                    continue;
                }

                let target_keyword = target_parameters.keyword_by_name(source_name.as_str());
                if target_keyword.is_some_and(|(target_index, target_parameter)| {
                    target_parameter.is_positional()
                        && (target_index <= source_index || target_has_unpacked_suffix)
                }) {
                    continue;
                }

                let Some((_, keyword)) = target_keyword.or(keyword_variadic) else {
                    continue;
                };

                // Beyond an uninhabited positional parameter, the keyword can only bind by name.
                // Otherwise the keyword must be uninhabited to avoid binding the source twice.
                let keyword_type = if positional_limit.is_some_and(|limit| source_index >= limit) {
                    source_parameter.annotated_type()
                } else {
                    Type::Never
                };
                let no_collision = self.check_type_pair(db, keyword.annotated_type(), keyword_type);
                result.intersect(db, self.constraints, no_collision);
                if try_constraint!(self.try_is_never_satisfied(db, result)) {
                    // Still allow the ParamSpec handling below to preserve its inferred binding.
                    keyword_collision_checks = false;
                    break;
                }
            }
        }

        let check_types = |result: &mut ConstraintSet<'db, 'c>,
                           target_ty: Type<'db>,
                           source_ty: Type<'db>,
                           target_name: Option<&Name>,
                           target_index: usize| {
            match (target_ty, source_ty) {
                // This is a special case where the _same_ components of two different `ParamSpec`
                // type variables are assignable to each other when they're both in an inferable
                // position.
                //
                // `ParamSpec` type variables can only occur in parameter lists so this special case
                // is present here instead of in `TypeRelationChecker::check_type_pair`.
                (Type::TypeVar(typevar1), Type::TypeVar(typevar2))
                    if typevar1.paramspec_attr(db).is_some()
                        && typevar1.paramspec_attr(db) == typevar2.paramspec_attr(db)
                        && typevar1
                            .without_paramspec_attr(db)
                            .is_inferable(db, self.inferable)
                        && typevar2
                            .without_paramspec_attr(db)
                            .is_inferable(db, self.inferable) =>
                {
                    return true;
                }
                _ => {}
            }

            // `*args: P.args` and `**kwargs: P.kwargs` hold whatever `P` takes, so each argument
            // passed through them could be anything. The types of the variadics themselves are
            // those of the tuple and the dictionary the arguments are gathered in.
            let holds_any_argument = |ty: Type<'db>| {
                ty.as_typevar().is_some_and(|typevar| {
                    typevar.paramspec_attr(db).is_some()
                        && !typevar
                            .without_paramspec_attr(db)
                            .is_inferable(db, self.inferable)
                })
            };
            let is_paramspec_component = |ty: Type<'db>| {
                ty.as_typevar()
                    .is_some_and(|typevar| typevar.paramspec_attr(db).is_some())
            };
            let target_ty = if holds_any_argument(target_ty) && !is_paramspec_component(source_ty) {
                Type::object()
            } else {
                target_ty
            };

            let constraint_set = self.check_type_pair(db, target_ty, source_ty);
            if let Some(context) = self.report_context()
                && constraint_set.is_never_satisfied(db, env, self.inferable)
            {
                let parameter = ParameterDescription::new(target_index, target_name);
                context.push(ErrorContext::IncompatibleParameterTypes {
                    source: source_ty,
                    target: target_ty,
                    parameter,
                });
            }
            // Continuing past a nonterminal contradiction can bind later `ParamSpec`s or
            // replace the diagnostic context that explains the incompatible parameter.
            result.intersect(db, self.constraints, constraint_set);
            match self.try_is_never_satisfied(db, *result) {
                Ok(never) => !never,
                Err(_) => {
                    *result = ConstraintSet::BudgetExceeded;
                    false
                }
            }
        };
        let parameter_must_have_default = |parameter: &Parameter<'db>, index: usize| {
            ErrorContext::RequiredParameterMustHaveDefault {
                parameter: ParameterDescription::new(index, parameter.name()),
            }
        };

        // The top signature is supertype of (and assignable from) all other signatures. It is a
        // subtype of no signature except itself, and assignable only to the gradual signature.
        if target_parameters.is_fully_top() {
            return result;
        }

        if self.typevar_evaluation.is_lazy() {
            let source_paramspec = source_parameters.as_paramspec_with_prefix();
            let target_paramspec = target_parameters.as_paramspec_with_prefix();

            // If either signature is a ParamSpec, the constraint set should bind the ParamSpec to
            // the other signature before the return-type and gradual/top fast paths can return
            // early. We also need to compare the return types here so a return-type mismatch still
            // preserves the inferred ParamSpec binding.
            match (source_paramspec, target_paramspec) {
                // self: `P`
                // other: `P`
                (Some(([], source_bound_typevar)), Some(([], target_bound_typevar))) => {
                    let param_spec_matches = self.check_paramspec_equivalence(
                        db,
                        source_bound_typevar,
                        target_bound_typevar,
                    );
                    result.intersect(db, self.constraints, param_spec_matches);
                    return result;
                }

                // self: `Concatenate[<prefix_params>, P]`
                // other: `P`
                (
                    Some((source_prefix_params, source_bound_typevar)),
                    Some(([], target_bound_typevar)),
                ) => {
                    let lower = Type::Callable(CallableType::paramspec_value_from_signatures(
                        db,
                        CallableSignature::single(Signature::new_generic(
                            source.generic_context,
                            Parameters::concatenate(
                                db,
                                source_prefix_params.to_vec(),
                                ConcatenateTail::ParamSpec(source_bound_typevar),
                            ),
                            Type::unknown(),
                        )),
                    ));
                    let param_spec_prefix_matches =
                        self.check_type_pair(db, lower, Type::TypeVar(target_bound_typevar));
                    result.intersect(db, self.constraints, param_spec_prefix_matches);
                    return result;
                }

                // self: `P`
                // other: `Concatenate[<prefix_params>, P]`
                (
                    Some(([], source_bound_typevar)),
                    Some((target_prefix_params, target_bound_typevar)),
                ) => {
                    let upper = Type::Callable(CallableType::paramspec_value_from_signatures(
                        db,
                        CallableSignature::single(Signature::new_generic(
                            target.generic_context,
                            Parameters::concatenate(
                                db,
                                target_prefix_params.to_vec(),
                                ConcatenateTail::ParamSpec(target_bound_typevar),
                            ),
                            Type::unknown(),
                        )),
                    ));
                    let param_spec_matches =
                        self.check_type_pair(db, Type::TypeVar(source_bound_typevar), upper);
                    result.intersect(db, self.constraints, param_spec_matches);
                    return result;
                }

                // self: `Concatenate[<prefix_params>, P]`
                // other: `Concatenate[<prefix_params>, P]`
                (
                    Some((source_prefix_params, source_bound_typevar)),
                    Some((target_prefix_params, target_bound_typevar)),
                ) => {
                    let mut parameters = ParametersZip {
                        current_source: None,
                        current_target: None,
                        source_iter: source_prefix_params.iter(),
                        target_iter: target_prefix_params.iter(),
                    };

                    // Note that in the following loop, the `Concatenate` case could come from a
                    // regular function signature like:
                    //
                    // ```python
                    // def test[**P](fn: Callable[P, None], /, x: int, *args: P.args, **kwargs: P.kwargs) -> None: ...
                    // ```
                    //
                    // Here, `fn` is positional-only parameter because of the `/` while `x` is a
                    // positional-or-keyword parameter.

                    let mut target_index = 0usize;
                    while let Some(EitherOrBoth::Both(source_param, target_param)) =
                        parameters.next()
                    {
                        match (source_param.kind(), target_param.kind()) {
                            (
                                ParameterKind::PositionalOnly {
                                    default_type: source_default,
                                    ..
                                }
                                | ParameterKind::PositionalOrKeyword {
                                    default_type: source_default,
                                    ..
                                },
                                ParameterKind::PositionalOnly {
                                    default_type: other_default,
                                    ..
                                },
                            ) => {
                                if source_default.is_none() && other_default.is_some() {
                                    return self.never();
                                }
                                if !check_types(
                                    &mut result,
                                    target_param.annotated_type(),
                                    source_param.annotated_type(),
                                    target_param.name(),
                                    target_index,
                                ) {
                                    return result;
                                }
                            }

                            (
                                ParameterKind::PositionalOrKeyword {
                                    name: self_name,
                                    default_type: source_default,
                                },
                                ParameterKind::PositionalOrKeyword {
                                    name: other_name,
                                    default_type: other_default,
                                },
                            ) => {
                                if self_name != other_name {
                                    if let Some(context) = self.report_context() {
                                        context.push(ErrorContext::ParameterNameMismatch {
                                            source_name: self_name.clone(),
                                            target_name: other_name.clone(),
                                        });
                                    }
                                    return self.never();
                                }
                                // The following checks are the same as positional-only parameters.
                                if source_default.is_none() && other_default.is_some() {
                                    return self.never();
                                }
                                if !check_types(
                                    &mut result,
                                    target_param.annotated_type(),
                                    source_param.annotated_type(),
                                    target_param.name(),
                                    target_index,
                                ) {
                                    return result;
                                }
                            }

                            _ => return self.never(),
                        }
                        target_index += 1;
                    }

                    let (mut source_params, mut target_params) = parameters.into_remaining();

                    // At this point, we should've exhausted at least one of the parameter lists,
                    // so only one side can have remaining prefix parameters.
                    if let Some(source_param) = source_params.next() {
                        let lower = Type::Callable(CallableType::paramspec_value_from_signatures(
                            db,
                            CallableSignature::single(
                                Signature::new_generic(
                                    source.generic_context,
                                    Parameters::concatenate(
                                        db,
                                        std::iter::once(source_param.clone())
                                            .chain(source_params.cloned())
                                            .collect(),
                                        ConcatenateTail::ParamSpec(source_bound_typevar),
                                    ),
                                    Type::unknown(),
                                )
                                .with_source_overload_index(source.source_overload_index()),
                            ),
                        ));
                        let param_spec_prefix_matches =
                            self.check_type_pair(db, lower, Type::TypeVar(target_bound_typevar));
                        result.intersect(db, self.constraints, param_spec_prefix_matches);
                    } else if let Some(target_param) = target_params.next() {
                        let upper = Type::Callable(CallableType::paramspec_value_from_signatures(
                            db,
                            CallableSignature::single(
                                Signature::new_generic(
                                    target.generic_context,
                                    Parameters::concatenate(
                                        db,
                                        std::iter::once(target_param.clone())
                                            .chain(target_params.cloned())
                                            .collect(),
                                        ConcatenateTail::ParamSpec(target_bound_typevar),
                                    ),
                                    Type::unknown(),
                                )
                                .with_source_overload_index(target.source_overload_index()),
                            ),
                        ));
                        let param_spec_prefix_matches =
                            self.check_type_pair(db, Type::TypeVar(source_bound_typevar), upper);
                        result.intersect(db, self.constraints, param_spec_prefix_matches);
                    } else {
                        // When the prefixes match exactly, we just relate the remaining tails.
                        let param_spec_matches = self.check_paramspec_equivalence(
                            db,
                            source_bound_typevar,
                            target_bound_typevar,
                        );
                        result.intersect(db, self.constraints, param_spec_matches);
                    }
                    return result;
                }

                // self: callable without ParamSpec
                // other: `P`
                (None, Some(([], target_bound_typevar))) => {
                    let lower = Type::Callable(CallableType::paramspec_value_from_signatures(
                        db,
                        CallableSignature::single(
                            Signature::new_generic(
                                source.generic_context,
                                source_parameters.clone(),
                                Type::unknown(),
                            )
                            .with_source_overload_index(source.source_overload_index()),
                        ),
                    ));
                    let param_spec_matches =
                        self.check_type_pair(db, lower, Type::TypeVar(target_bound_typevar));
                    result.intersect(db, self.constraints, param_spec_matches);
                    return result;
                }

                // self: callable without ParamSpec
                // other: `Concatenate[<prefix_params>, P]`
                (None, Some((target_prefix_params, target_bound_typevar))) => {
                    // Loop over self parameters and target_prefix_params in a similar manner to the
                    // above loop
                    let mut parameters = ParametersZip {
                        current_source: None,
                        current_target: None,
                        source_iter: source_parameters.iter(),
                        target_iter: target_prefix_params.iter(),
                    };

                    let mut target_index = 0usize;
                    while let Some(next_parameter) = parameters.next() {
                        match next_parameter {
                            EitherOrBoth::Left(_) => {
                                // If the non-Concatenate callable has remaining parameters, they
                                // should be bound to the `ParamSpec` in other.
                                break;
                            }
                            EitherOrBoth::Right(_) => {
                                return self.never();
                            }
                            EitherOrBoth::Both(source_param, target_param) => {
                                match (source_param.kind(), target_param.kind()) {
                                    (
                                        ParameterKind::PositionalOnly {
                                            default_type: source_default,
                                            ..
                                        }
                                        | ParameterKind::PositionalOrKeyword {
                                            default_type: source_default,
                                            ..
                                        },
                                        ParameterKind::PositionalOnly {
                                            default_type: target_default,
                                            ..
                                        },
                                    ) => {
                                        if source_default.is_none() && target_default.is_some() {
                                            return self.never();
                                        }
                                        if !check_types(
                                            &mut result,
                                            target_param.annotated_type(),
                                            source_param.annotated_type(),
                                            target_param.name(),
                                            target_index,
                                        ) {
                                            return result;
                                        }
                                    }

                                    (
                                        ParameterKind::PositionalOrKeyword {
                                            name: source_name,
                                            default_type: source_default,
                                        },
                                        ParameterKind::PositionalOrKeyword {
                                            name: target_name,
                                            default_type: target_default,
                                        },
                                    ) => {
                                        if source_name != target_name {
                                            return self.never();
                                        }
                                        // The following checks are the same as positional-only parameters.
                                        if source_default.is_none() && target_default.is_some() {
                                            return self.never();
                                        }
                                        if !check_types(
                                            &mut result,
                                            target_param.annotated_type(),
                                            source_param.annotated_type(),
                                            target_param.name(),
                                            target_index,
                                        ) {
                                            return result;
                                        }
                                    }

                                    (
                                        ParameterKind::Variadic { .. },
                                        ParameterKind::PositionalOnly { .. }
                                        | ParameterKind::PositionalOrKeyword { .. },
                                    ) => {
                                        if !check_types(
                                            &mut result,
                                            target_param.annotated_type(),
                                            source_param.annotated_type(),
                                            target_param.name(),
                                            target_index,
                                        ) {
                                            return result;
                                        }

                                        while let Some(target_param) = parameters.peek_target() {
                                            target_index += 1;
                                            if !check_types(
                                                &mut result,
                                                target_param.annotated_type(),
                                                source_param.annotated_type(),
                                                target_param.name(),
                                                target_index,
                                            ) {
                                                return result;
                                            }
                                            parameters.next_target();
                                        }

                                        break;
                                    }

                                    _ => return self.never(),
                                }
                            }
                        }
                        target_index += 1;
                    }

                    let (source_params, _) = parameters.into_remaining();
                    let source_params =
                        source_parameters.with_transformed_parameters(source_params.cloned());
                    let lower = Type::Callable(CallableType::paramspec_value_from_signatures(
                        db,
                        CallableSignature::single(
                            Signature::new_generic(
                                source.generic_context,
                                source_params,
                                Type::unknown(),
                            )
                            .with_source_overload_index(source.source_overload_index()),
                        ),
                    ));
                    let param_spec_prefix_matches =
                        self.check_type_pair(db, lower, Type::TypeVar(target_bound_typevar));
                    result.intersect(db, self.constraints, param_spec_prefix_matches);

                    return result;
                }

                // self: `P`
                // other: callable without ParamSpec
                (Some(([], source_bound_typevar)), None) => {
                    let upper = Type::Callable(CallableType::paramspec_value_from_signatures(
                        db,
                        CallableSignature::single(
                            Signature::new_generic(
                                target.generic_context,
                                target_parameters.clone(),
                                Type::unknown(),
                            )
                            .with_source_overload_index(target.source_overload_index()),
                        ),
                    ));
                    let param_spec_matches =
                        self.check_type_pair(db, Type::TypeVar(source_bound_typevar), upper);
                    result.intersect(db, self.constraints, param_spec_matches);
                    return result;
                }

                // self: `Concatenate[<prefix_params>, P]`
                // other: callable without ParamSpec
                (Some((source_prefix_params, source_bound_typevar)), None) => {
                    let mut parameters = ParametersZip {
                        current_source: None,
                        current_target: None,
                        source_iter: source_prefix_params.iter(),
                        target_iter: target_parameters.iter(),
                    };

                    if target_parameters.kind() != ParametersKind::Gradual {
                        let mut target_index = 0usize;
                        while let Some(next_parameter) = parameters.next() {
                            match next_parameter {
                                EitherOrBoth::Left(_) => {
                                    return self.never();
                                }
                                EitherOrBoth::Right(_) => {
                                    // If the non-Concatenate callable has remaining parameters, they
                                    // should be bound to the `ParamSpec` in self.
                                    break;
                                }
                                EitherOrBoth::Both(source_param, target_param) => {
                                    match (source_param.kind(), target_param.kind()) {
                                        (
                                            ParameterKind::PositionalOnly {
                                                default_type: source_default,
                                                ..
                                            }
                                            | ParameterKind::PositionalOrKeyword {
                                                default_type: source_default,
                                                ..
                                            },
                                            ParameterKind::PositionalOnly {
                                                default_type: target_default,
                                                ..
                                            },
                                        ) => {
                                            if source_default.is_none() && target_default.is_some()
                                            {
                                                return self.never();
                                            }
                                            if !check_types(
                                                &mut result,
                                                target_param.annotated_type(),
                                                source_param.annotated_type(),
                                                target_param.name(),
                                                target_index,
                                            ) {
                                                return result;
                                            }
                                        }

                                        (
                                            ParameterKind::PositionalOrKeyword {
                                                name: source_name,
                                                default_type: source_default,
                                            },
                                            ParameterKind::PositionalOrKeyword {
                                                name: target_name,
                                                default_type: target_default,
                                            },
                                        ) => {
                                            if source_name != target_name {
                                                return self.never();
                                            }
                                            // The following checks are the same as positional-only parameters.
                                            if source_default.is_none() && target_default.is_some()
                                            {
                                                return self.never();
                                            }
                                            if !check_types(
                                                &mut result,
                                                target_param.annotated_type(),
                                                source_param.annotated_type(),
                                                target_param.name(),
                                                target_index,
                                            ) {
                                                return result;
                                            }
                                        }

                                        _ => return self.never(),
                                    }
                                }
                            }
                            target_index += 1;
                        }
                    }

                    let (_, target_params) = parameters.into_remaining();
                    let target_params =
                        target_parameters.with_transformed_parameters(target_params.cloned());
                    let upper = Type::Callable(CallableType::paramspec_value_from_signatures(
                        db,
                        CallableSignature::single(
                            Signature::new_generic(
                                target.generic_context,
                                target_params,
                                Type::unknown(),
                            )
                            .with_source_overload_index(target.source_overload_index()),
                        ),
                    ));
                    let param_spec_prefix_matches =
                        self.check_type_pair(db, Type::TypeVar(source_bound_typevar), upper);
                    result.intersect(db, self.constraints, param_spec_prefix_matches);

                    return result;
                }

                // Both self and other are callables without ParamSpecs
                (None, None) => {}
            }
        }

        if !return_type_checks || !keyword_collision_checks {
            return result;
        }

        if source_parameters.is_top() && target_is_top {
            // only the fixed parameters are known of the source
            source_parameters = source_parameters.without_variadics();
        } else if source_parameters.is_top() {
            if target_is_gradual {
                return if self.relation == TypeRelation::Assignability {
                    result
                } else {
                    self.never()
                };
            }
            if let Some(context) = self.report_context() {
                context.push(ErrorContext::TopCallableAssignedToNonTop {
                    return_type: source.return_ty,
                });
            }
            return self.never();
        }

        // Keep an unpacked target TypeVarTuple for the parameter loop so it can infer the pack.
        if target_typevartuple.is_none() {
            if self.relation.is_assignability()
                && (source_parameters.is_fully_gradual() || target_parameters.is_fully_gradual())
            {
                return result;
            }
            if source_is_gradual && !self.relation.is_assignability() {
                if target_is_gradual && matches!(self.relation, TypeRelation::Redundancy { .. }) {
                    source_parameters = source_parameters.with_unrestricted_variadics();
                } else {
                    // Some materialization of the source could require an extra argument.
                    return self.never();
                }
            }
            if let Some(parameters) = gradual_target {
                target_parameters = parameters;
                if specialize_target_tail
                    && let Some((prefix, tail)) = source_parameters.as_paramspec_with_prefix()
                    && !tail.is_inferable(db, self.inferable)
                {
                    // Only the fixed prefix of a caller-owned ParamSpec is guaranteed.
                    source_parameters = Parameters::standard(prefix.iter().cloned());
                }
            }
        }

        // Align the fixed target prefix and suffix before entering the parameter loop so that the
        // target TypeVarTuple captures only the source parameter entries between them.
        let typevartuple_source_parameter_count = if let Some((typevartuple_index, _)) =
            target_typevartuple
        {
            let source_positional_len = source_parameters
                .iter()
                .take_while(|parameter| parameter.is_positional() || parameter.is_variadic())
                .count();
            let target_suffix_len = target_parameters.as_slice()[typevartuple_index + 1..]
                .iter()
                .take_while(|parameter| parameter.is_positional())
                .count();

            let source_capture_start = if let Some((source_variadic_index, _)) = source_parameters
                .variadic()
                .filter(|(index, _)| *index < source_positional_len)
            {
                let source_suffix_len = source_positional_len - source_variadic_index - 1;
                if source_suffix_len < target_suffix_len {
                    return self.never();
                }

                if source_variadic_index < typevartuple_index {
                    source_variadic_index + 1
                } else {
                    typevartuple_index
                }
            } else {
                typevartuple_index
            };
            let Some(source_parameter_count) = source_positional_len
                .checked_sub(source_capture_start)
                .and_then(|len| len.checked_sub(target_suffix_len))
            else {
                return self.never();
            };
            Some(source_parameter_count)
        } else {
            None
        };
        let as_target_typevartuple = |parameter: &Parameter<'db>| match (
            target_typevartuple,
            typevartuple_source_parameter_count,
        ) {
            (Some((_, typevartuple)), Some(source_parameter_count))
                if parameter.is_variadic()
                    && parameter.has_starred_annotation()
                    && parameter.annotated_type() == Type::TypeVar(typevartuple) =>
            {
                Some(source_parameter_count)
            }
            _ => None,
        };
        let mut parameters = ParametersZip {
            current_source: None,
            current_target: None,
            source_iter: source_parameters.iter(),
            target_iter: target_parameters.iter(),
        };

        // Target parameters whose positional form has matched but whose keyword form
        // binds a different source parameter.
        let mut target_keywords = Vec::new();
        let mut target_index = 0usize;
        let mut reuse_current_source = false;

        loop {
            let next_parameter = if std::mem::take(&mut reuse_current_source) {
                parameters.next_reusing_source()
            } else {
                parameters.next()
            };
            let Some(next_parameter) = next_parameter else {
                if target_keywords.is_empty() {
                    // All parameters have been checked or both the parameter lists were empty.
                    // In either case, `source` is a subtype of `target`.
                    return result;
                }
                // Check the remaining keyword forms by name below.
                break;
            };

            // a target variadic that takes no positional argument asks nothing of the source
            if let EitherOrBoth::Both(_, target_param) | EitherOrBoth::Right(target_param) =
                next_parameter
                && target_param.is_variadic()
                && target_parameters.has_empty_variadic(db)
            {
                reuse_current_source = matches!(next_parameter, EitherOrBoth::Both(..));
                target_index += 1;
                continue;
            }

            match next_parameter {
                EitherOrBoth::Left(source_parameter) => {
                    if source_parameter.is_variadic()
                        && source_parameter.has_starred_annotation()
                        && let Type::TypeVar(typevartuple) = source_parameter.annotated_type()
                        && typevartuple.is_typevartuple(db)
                    {
                        return self.never();
                    }
                    match source_parameter.kind() {
                        ParameterKind::KeywordOnly { .. }
                        | ParameterKind::KeywordVariadic { .. }
                            if !target_keywords.is_empty() =>
                        {
                            // If there are any unmatched keyword parameters in `other`, they need
                            // to be checked against the keyword-only / keyword-variadic parameters
                            // that will be done after this loop.
                            break;
                        }
                        ParameterKind::PositionalOnly { default_type, .. }
                        | ParameterKind::PositionalOrKeyword { default_type, .. }
                        | ParameterKind::KeywordOnly { default_type, .. } => {
                            // For `source <: target` to be valid, if there are no more parameters
                            // in `target`, then the non-variadic parameters in `source` must have a
                            // default value.
                            if default_type.is_none() && !specialize_target_tail {
                                if let Some(context) = self.report_context() {
                                    let parameter = ParameterDescription::new(
                                        target_index,
                                        source_parameter.name(),
                                    );
                                    context
                                        .push(ErrorContext::ExtraRequiredParameter { parameter });
                                }
                                return self.never();
                            }
                        }
                        ParameterKind::Variadic { .. } | ParameterKind::KeywordVariadic { .. } => {
                            // Variadic parameters don't have any restrictions in this context, so
                            // we'll just continue to the next parameter set.
                        }
                    }
                }

                EitherOrBoth::Right(target_parameter) => {
                    if let Some(source_parameter_count) = as_target_typevartuple(target_parameter) {
                        assert_eq!(
                            source_parameter_count, 0,
                            "an exhausted source signature cannot provide parameters \
                            to a TypeVarTuple"
                        );
                        if !check_types(
                            &mut result,
                            target_parameter.annotated_type(),
                            Type::empty_tuple(db, env),
                            target_parameter.name(),
                            target_index,
                        ) {
                            return result;
                        }
                        target_index += 1;
                        continue;
                    }

                    // If there are more parameters in `target` than in `source`, then `source` is
                    // not a subtype of `target`.
                    if let Some(context) = self.report_context()
                        && target_parameters.as_paramspec_with_prefix().is_none()
                    {
                        let error_context = match target_parameter.kind() {
                            ParameterKind::PositionalOnly { .. }
                            | ParameterKind::PositionalOrKeyword { .. }
                            | ParameterKind::KeywordOnly { .. } => ErrorContext::MissingParameter {
                                parameter: ParameterDescription::new(
                                    target_index,
                                    target_parameter.name(),
                                ),
                            },
                            ParameterKind::Variadic { .. } => {
                                ErrorContext::MissingVariadicPositionalParameter
                            }
                            ParameterKind::KeywordVariadic { .. } => {
                                ErrorContext::MissingVariadicKeywordParameter
                            }
                        };
                        context.push(error_context);
                    }
                    return self.never();
                }

                EitherOrBoth::Both(source_param, target_param) => {
                    match (source_param.kind(), target_param.kind()) {
                        (
                            _,
                            ParameterKind::PositionalOnly { .. }
                            | ParameterKind::PositionalOrKeyword { .. },
                        ) if source_param.is_positional() => {
                            if let Some(target_name) = target_param.keyword_name()
                                && source_param.keyword_name() != Some(target_name)
                            {
                                if !source_param.has_default() || !match_variadic_prefix {
                                    if let Some(context) = self.report_context() {
                                        context.push(match source_param.keyword_name() {
                                            Some(name) => ErrorContext::ParameterNameMismatch {
                                                source_name: name.clone(),
                                                target_name: target_name.clone(),
                                            },
                                            None => {
                                                ErrorContext::ParameterMustAcceptKeywordArguments {
                                                    source_name: source_param.name().cloned(),
                                                    target_name: target_name.clone(),
                                                }
                                            }
                                        });
                                    }
                                    return self.never();
                                }
                                // Positional calls bind this slot. Keyword calls omit it and
                                // must be accepted by a different slot or by **kwargs.
                                target_keywords.push(target_param);
                            }
                            if !source_param.has_default() && target_param.has_default() {
                                if let Some(context) = self.report_context() {
                                    context.push(parameter_must_have_default(
                                        source_param,
                                        target_index,
                                    ));
                                }
                                return self.never();
                            }
                            if !check_types(
                                &mut result,
                                target_param.annotated_type(),
                                source_param.annotated_type(),
                                target_param.name(),
                                target_index,
                            ) {
                                return result;
                            }
                        }

                        (
                            ParameterKind::Variadic { .. },
                            ParameterKind::PositionalOnly { .. }
                            | ParameterKind::PositionalOrKeyword { .. },
                        ) => {
                            if !check_types(
                                &mut result,
                                target_param.annotated_type(),
                                source_param.annotated_type(),
                                target_param.name(),
                                target_index,
                            ) {
                                return result;
                            }

                            if matches!(
                                target_param.kind(),
                                ParameterKind::PositionalOrKeyword { .. }
                            ) {
                                target_keywords.push(target_param);
                            }

                            // We've reached a variadic parameter in `source` which means there can
                            // be no more positional parameters after this in a valid AST. But, the
                            // current parameter in `target` is a positional-only which means there
                            // can be more positional parameters after this which could be either
                            // more positional-only parameters, standard parameters or a variadic
                            // parameter.
                            //
                            // So, any remaining positional parameters in `target` would need to be
                            // checked against the variadic parameter in `source`. This loop does
                            // that by only moving the `other` iterator forward.
                            while let Some(target_parameter) = parameters.peek_target() {
                                if as_target_typevartuple(target_parameter).is_some() {
                                    break;
                                }
                                match target_parameter.kind() {
                                    ParameterKind::PositionalOrKeyword { .. } => {
                                        target_keywords.push(target_parameter);
                                    }
                                    ParameterKind::PositionalOnly { .. }
                                    | ParameterKind::Variadic { .. } => {}
                                    _ => {
                                        // Any other parameter kind cannot be checked against a
                                        // variadic parameter and is deferred to the next iteration.
                                        break;
                                    }
                                }
                                target_index += 1;
                                if !check_types(
                                    &mut result,
                                    target_parameter.annotated_type(),
                                    source_param.annotated_type(),
                                    target_parameter.name(),
                                    target_index,
                                ) {
                                    return result;
                                }
                                parameters.next_target();
                            }
                        }

                        (_, ParameterKind::Variadic { .. }) => {
                            if let Some(source_parameter_count) =
                                as_target_typevartuple(target_param)
                            {
                                let source_tail = parameters.source_iter.as_slice();
                                let captured_source_parameters = || {
                                    std::iter::once(source_param)
                                        .chain(source_tail)
                                        .take(source_parameter_count)
                                };
                                let inferred_tuple =
                                    if let Some((source_variadic_index, source_variadic)) =
                                        captured_source_parameters()
                                            .find_position(|parameter| parameter.is_variadic())
                                    {
                                        let variable = match source_variadic.annotated_type() {
                                            Type::TypeVar(typevartuple)
                                                if typevartuple.is_typevartuple(db) =>
                                            {
                                                VariableSegment::TypeVarTuple(typevartuple)
                                            }
                                            element => VariableSegment::Homogeneous(element),
                                        };
                                        Type::tuple(TupleType::mixed_with_segment(
                                            db,
                                            env,
                                            captured_source_parameters()
                                                .take(source_variadic_index)
                                                .map(Parameter::annotated_type),
                                            variable,
                                            captured_source_parameters()
                                                .skip(source_variadic_index + 1)
                                                .map(Parameter::annotated_type),
                                        ))
                                    } else {
                                        Type::heterogeneous_tuple(
                                            db,
                                            env,
                                            captured_source_parameters()
                                                .map(Parameter::annotated_type),
                                        )
                                    };

                                reuse_current_source = source_parameter_count == 0;
                                for _ in 1..source_parameter_count {
                                    parameters.next_source();
                                }

                                if !check_types(
                                    &mut result,
                                    target_param.annotated_type(),
                                    inferred_tuple,
                                    target_param.name(),
                                    target_index,
                                ) {
                                    return result;
                                }
                                target_index += 1;

                                if source_parameters.is_gradual() {
                                    return match self.relation {
                                        TypeRelation::Assignability => result,
                                        TypeRelation::Subtyping
                                        | TypeRelation::Redundancy { .. } => self.never(),
                                    };
                                }
                                continue;
                            }

                            let target_suffix_len = parameters
                                .target_iter
                                .as_slice()
                                .iter()
                                .take_while(|parameter| parameter.is_positional())
                                .count();
                            let mut source_param = source_param;
                            let mut prefix_len = 0;
                            while match_variadic_prefix
                                && !source_has_unpacked_suffix
                                && source_param.is_positional()
                                && (prefix_len < target_suffix_len || source_param.has_default())
                            {
                                // The suffix sets the minimum number of remaining positional
                                // arguments. Each source slot can receive a variadic element or
                                // any suffix element up to the same position.
                                prefix_len += 1;
                                let suffix = parameters
                                    .target_iter
                                    .clone()
                                    .take(prefix_len.min(target_suffix_len));
                                for (offset, argument) in
                                    std::iter::once(target_param).chain(suffix).enumerate()
                                {
                                    if !check_types(
                                        &mut result,
                                        argument.annotated_type(),
                                        source_param.annotated_type(),
                                        argument.name(),
                                        target_index + offset,
                                    ) {
                                        return result;
                                    }
                                }
                                let Some(next) = parameters.next_source() else {
                                    return self.never();
                                };
                                source_param = next;
                            }
                            if !source_param.is_variadic() {
                                if let Some(context) = self.report_context()
                                    && target_parameters.as_paramspec_with_prefix().is_none()
                                {
                                    let parameter = ParameterDescription::new(
                                        target_index,
                                        source_param.name(),
                                    );
                                    context
                                        .push(ErrorContext::ExtraRequiredParameter { parameter });
                                }
                                return self.never();
                            }
                            if !check_types(
                                &mut result,
                                target_param.annotated_type(),
                                source_param.annotated_type(),
                                target_param.name(),
                                target_index,
                            ) {
                                return result;
                            }

                            // Align fixed suffixes from the end, reusing the source variadic for
                            // any additional target suffix elements.
                            let source_suffix_len = parameters
                                .source_iter
                                .as_slice()
                                .iter()
                                .take_while(|parameter| parameter.is_positional())
                                .count();
                            for _ in source_suffix_len..target_suffix_len {
                                let Some(target_parameter) = parameters.peek_target() else {
                                    break;
                                };
                                target_index += 1;
                                if !check_types(
                                    &mut result,
                                    target_parameter.annotated_type(),
                                    source_param.annotated_type(),
                                    target_parameter.name(),
                                    target_index,
                                ) {
                                    return result;
                                }
                                parameters.next_target();
                            }
                        }

                        (
                            ParameterKind::KeywordOnly { name, .. },
                            ParameterKind::PositionalOnly { .. }
                            | ParameterKind::PositionalOrKeyword { .. },
                        ) => {
                            if let Some(context) = self.report_context() {
                                context.push(
                                    ErrorContext::ParameterMustAcceptPositionalArguments {
                                        name: name.clone(),
                                    },
                                );
                            }
                            return self.never();
                        }

                        (
                            _,
                            ParameterKind::KeywordOnly { .. }
                            | ParameterKind::KeywordVariadic { .. },
                        ) => {
                            // Keyword parameters are not considered in this loop as the order of
                            // parameters is not important for them and so they are checked by
                            // doing name-based lookups.
                            break;
                        }

                        _ => return self.never(),
                    }
                    target_index += 1;
                }
            }
        }

        // At this point, the remaining parameters in `target` are keyword-only or keyword-variadic.
        // But, `source` could contain any unmatched positional parameters.
        let (source_params, target_params) = parameters.into_remaining();

        // Collect all the keyword-only parameters and the unmatched standard parameters.
        let mut source_keywords = FxHashMap::default();

        // Type of the variadic keyword parameter in `source`.
        //
        // This is an option representing the presence (and annotated type) of a keyword-variadic
        // parameter in `source`.
        let mut source_keyword_variadic: Option<Type<'db>> = None;

        for source_param in source_params {
            match source_param.kind() {
                ParameterKind::KeywordOnly { name, .. }
                | ParameterKind::PositionalOrKeyword { name, .. } => {
                    source_keywords.insert(name.as_str(), source_param);
                }
                ParameterKind::KeywordVariadic { .. } => {
                    source_keyword_variadic = Some(source_param.annotated_type());
                }
                ParameterKind::PositionalOnly { default_type, .. } => {
                    // These are the unmatched positional-only parameters in `source` from the
                    // previous loop. They cannot be matched against any parameter in `target` which
                    // only contains keyword-only and keyword-variadic parameters. However, if the
                    // parameter has a default, it's valid because callers don't need to provide it.
                    if default_type.is_none() && !specialize_target_tail {
                        if let Some(context) = self.report_context() {
                            if let Some(source_name) = source_param.name()
                                && target_parameters
                                    .iter()
                                    .any(|target_param| target_param.name() == Some(source_name))
                            {
                                context.push(ErrorContext::ParameterMustAcceptKeywordArguments {
                                    source_name: Some(source_name.clone()),
                                    target_name: source_name.clone(),
                                });
                            } else {
                                let parameter =
                                    ParameterDescription::new(target_index, source_param.name());
                                context.push(ErrorContext::ExtraRequiredParameter { parameter });
                            }
                        }
                        return self.never();
                    }
                }
                ParameterKind::Variadic { .. } => {}
            }
        }

        for target_param in target_keywords.into_iter().chain(target_params) {
            match target_param.kind() {
                ParameterKind::KeywordOnly {
                    name: target_name,
                    default_type: target_default,
                }
                | ParameterKind::PositionalOrKeyword {
                    name: target_name,
                    default_type: target_default,
                } => {
                    let source_param = source_keywords.remove(&**target_name).or_else(|| {
                        // For a deferred keyword, its destination may already have been
                        // compared positionally with a different target parameter.
                        if target_param.is_positional() {
                            source_parameters
                                .keyword_by_name(target_name)
                                .map(|(_, param)| param)
                        } else {
                            None
                        }
                    });
                    if let Some(source_param) = source_param {
                        // The positional form of this call fills a different source slot.
                        if !source_param.has_default() && target_param.is_positional() {
                            if let Some(context) = self.report_context() {
                                context.push(ErrorContext::ExtraRequiredParameter {
                                    parameter: ParameterDescription::new(
                                        target_index,
                                        source_param.name(),
                                    ),
                                });
                            }
                            return self.never();
                        }

                        match source_param.kind() {
                            ParameterKind::PositionalOrKeyword {
                                default_type: source_default,
                                ..
                            }
                            | ParameterKind::KeywordOnly {
                                default_type: source_default,
                                ..
                            } => {
                                if source_default.is_none() && target_default.is_some() {
                                    if let Some(context) = self.report_context() {
                                        context.push(parameter_must_have_default(
                                            source_param,
                                            target_index,
                                        ));
                                    }
                                    return self.never();
                                }
                                if !check_types(
                                    &mut result,
                                    target_param.annotated_type(),
                                    source_param.annotated_type(),
                                    target_param.name(),
                                    target_index,
                                ) {
                                    return result;
                                }
                            }
                            _ => unreachable!(
                                "`source_keywords` should only contain keyword-only or standard parameters"
                            ),
                        }
                    } else if let Some(source_keyword_variadic) = source_keyword_variadic {
                        if !check_types(
                            &mut result,
                            target_param.annotated_type(),
                            source_keyword_variadic,
                            target_param.name(),
                            target_index,
                        ) {
                            return result;
                        }
                    } else {
                        if let Some(context) = self.report_context() {
                            let parameter =
                                ParameterDescription::new(target_index, target_param.name());
                            context.push(ErrorContext::MissingParameter { parameter });
                        }
                        return self.never();
                    }
                }
                ParameterKind::KeywordVariadic { .. } => {
                    let Some(source_keyword_variadic) = source_keyword_variadic else {
                        // For a `source <: target` relationship, if `target` has a keyword variadic
                        // parameter, `source` must also have a keyword variadic parameter.
                        if let Some(context) = self.report_context()
                            && target_parameters.as_paramspec_with_prefix().is_none()
                        {
                            context.push(ErrorContext::MissingVariadicKeywordParameter);
                        }
                        return self.never();
                    };

                    // An explicit source keyword takes precedence over its `**kwargs`. Unless
                    // the target also binds that name explicitly, values from its keyword
                    // variadic must therefore be compatible with the source parameter too.
                    for source_param in &source_parameters {
                        let Some(source_name) = source_param.keyword_name() else {
                            continue;
                        };
                        if !source_keywords.contains_key(source_name.as_str())
                            || target_parameters
                                .keyword_by_name(source_name.as_str())
                                .is_some()
                        {
                            continue;
                        }
                        if !check_types(
                            &mut result,
                            target_param.annotated_type(),
                            source_param.annotated_type(),
                            Some(source_name),
                            target_index,
                        ) {
                            return result;
                        }
                    }

                    if !check_types(
                        &mut result,
                        target_param.annotated_type(),
                        source_keyword_variadic,
                        target_param.name(),
                        target_index,
                    ) {
                        return result;
                    }
                }
                _ => {
                    // This can only occur in case of a syntax error.
                    return self.never();
                }
            }
        }

        // If there are still unmatched keyword parameters from `source`, then they should be
        // optional otherwise the subtype relation is invalid.
        #[expect(
            clippy::iter_over_hash_type,
            reason = "any required unmatched keyword parameter makes the relation invalid"
        )]
        for (_, source_param) in source_keywords {
            if !source_param.has_default() && !specialize_target_tail {
                if let Some(context) = self.report_context() {
                    let parameter = ParameterDescription::new(target_index, source_param.name());
                    context.push(ErrorContext::ExtraRequiredParameter { parameter });
                }
                return self.never();
            }
        }

        result
    }
}

/// The tail of a `Concatenate[T1, T2, Tn, tail]` form.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) enum ConcatenateTail<'db> {
    /// Represents the `Concatenate[T1, T2, Tn, ...]` form where the prefix parameters are followed
    /// by a gradual `*args: Any, **kwargs: Any`.
    Gradual,

    /// Represents the `Concatenate[T1, T2, Tn, P]` form where the prefix parameters are followed by
    /// a `ParamSpec` type variable.
    ParamSpec(BoundTypeVarInstance<'db>),
}

/// The kind of parameter list represented.
///
/// For annotation-derived parameter lists, the kind records the form of the original annotation
/// and must be preserved when its parameter types are transformed. In particular, specializing a
/// standard `(*args: T, **kwargs: T)` parameter list with `T = Any` does not make it gradual.
#[derive(
    Copy, Clone, Debug, Default, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue,
)]
pub(crate) enum ParametersKind<'db> {
    /// A standard parameter list.
    #[default]
    Standard,

    /// A parameter list with a gradual variadic pair, optionally alongside fixed parameters.
    ///
    /// Per [the typing specification], the pair `*args: Any, **kwargs: Any` is equivalent to
    /// `...`. Other parameters retain their names, kinds, types, and defaults. A positional-only
    /// prefix followed by the pair is represented by `Concatenate(ConcatenateTail::Gradual)`.
    ///
    /// Note: This flag can also result from invalid forms of `Callable` annotations.
    ///
    /// [the typing specification]: https://typing.python.org/en/latest/spec/callables.html#meaning-of-in-callable
    Gradual,

    /// Represents the "top" parameters: top materialization of Gradual parameters, or infinite
    /// union of all possible parameter signatures. Any fixed parameters are ones that all of those
    /// signatures have, as in the top materialization of `Concatenate[int, ...]`.
    Top,

    /// Represents a parameter list containing a `ParamSpec` as the _only_ parameter.
    ///
    /// Note that this is distinct from a parameter list _containing_ a `ParamSpec` which is
    /// represented using the `Concatenate` variant.
    ParamSpec(BoundTypeVarInstance<'db>),

    /// Represents a parameter list containing positional-only parameters followed by either a
    /// gradual form (`...`) or a `ParamSpec`.
    ///
    /// This is used to represent the parameter list of a `Concatenate[T1, T2, Tn, ...]` and
    /// `Concatenate[T1, T2, Tn, P]` form.
    Concatenate(ConcatenateTail<'db>),

    /// basedpython: a `ParamSpec`, after positional parameters if any, with keyword-only
    /// parameters added to it: `(T1, …, **P, k: K, …) -> R`, or the `def` that implements one,
    /// `def f(a: T1, *args: P.args, k: K, **kwargs: P.kwargs)`
    ///
    /// the list is the positional prefix, `*args: P.args`, the keyword-only suffix, then
    /// `**kwargs: P.kwargs`. `Concatenate` has no spelling for it
    ParamSpecWithSuffix(BoundTypeVarInstance<'db>),
}

/// Represents a list of parameters in a function signature.
///
/// ## Representation
///
/// The way this is represented internally is a bit subtle given that both `value` and `kind` fields
/// need to follow certain invariants to correctly represent the different forms of parameter lists.
///
/// The `value` field should contain the parameters that participate in the callable signature
/// proper. For example, even if this represents a `Gradual` form, the `value` field should still
/// contain the `*args: Any` and `**kwargs: Any` parameter. A `**kwargs: Unpack[TypedDict]`
/// parameter is normalized to the keyword-only parameters exposed to callers plus a possible
/// trailing `**kwargs` parameter for explicit extra items or an open `TypedDict`.
///
/// The `kind` field is used to indicate the specific form of the parameter list which can,
/// optionally, include additional information such as the bound `ParamSpec` type variable.
// TODO: Given how the current structure is laid out which needs to follow certain invariants
// between the `value` and `kind` field, it would be better to structure it such that these
// invariants are followed at the type level instead.
#[derive(Clone, Debug, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
struct ParametersData<'db> {
    // TODO: use SmallVec here once invariance bug is fixed
    value: Box<[Parameter<'db>]>,
    kind: ParametersKind<'db>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) struct Parameters<'db> {
    data: Arc<ParametersData<'db>>,
}

impl<'db> Parameters<'db> {
    /// Create a parameter list with an explicit kind.
    ///
    /// This constructor does not infer the kind from the parameter types or normalize an unpacked
    /// `TypedDict`. Use [`Self::standard`] for a known standard parameter list and
    /// [`Self::from_annotation`] when the kind should be inferred from annotations; preserve the
    /// existing kind when transforming a parameter list.
    fn new(value: impl Into<Box<[Parameter<'db>]>>, kind: ParametersKind<'db>) -> Self {
        let value = value.into();
        if value.is_empty() && kind == ParametersKind::Standard {
            return Self::empty();
        }
        Self {
            data: Arc::new(ParametersData { value, kind }),
        }
    }

    /// Create a parameter list, normalizing it and inferring its kind from annotations.
    ///
    /// Unpacking a bottom tuple produces [top parameters](Self::top), since no call is valid.
    /// The kind of the parameter list is determined based on the provided parameters. Specifically,
    /// if the parameter list contains `*args` and `**kwargs`, then it checks their annotated types
    /// and the presence of other parameter kinds to determine if they represent a gradual form, a
    /// `ParamSpec`, or a `Concatenate` form. `**kwargs: Unpack[TypedDict]` is normalized here by
    /// synthesizing keyword-only parameters for the unpacked keys and a possible trailing
    /// `**kwargs` parameter for explicit extra items or an open `TypedDict`.
    pub(crate) fn from_annotation(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        parameters: impl IntoIterator<Item = Parameter<'db>>,
    ) -> Self {
        Self::from_written(db, env, GradualReading::Spec, parameters)
    }

    /// basedpython: [`Self::from_annotation`] for a parameter list as a module writes it, which
    /// `reading` says how to read
    ///
    /// The typing spec reads `*args: Any, **kwargs: Any` as `...`. A module that reads only `Any`
    /// as gradual has these take any arguments, each unchecked, and writes the gradual pair as
    /// `*args: *dynamic, **kwargs: **dynamic`.
    pub(crate) fn from_written(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        reading: GradualReading,
        parameters: impl IntoIterator<Item = Parameter<'db>>,
    ) -> Self {
        let mut parameters: Vec<Parameter<'db>> = parameters.into_iter().collect();
        let mut is_gradual_pair = !reading.is_explicit();
        if reading.is_explicit()
            && parameters
                .iter()
                .any(|parameter| parameter.is_variadic() && parameter.is_gradual_half(db, env))
            && parameters.iter().any(|parameter| {
                parameter.is_keyword_variadic() && parameter.is_gradual_half(db, env)
            })
        {
            is_gradual_pair = true;
            for parameter in &mut parameters {
                parameter.make_gradual_half_plain(db);
            }
        }
        let mut value: Vec<Parameter<'db>> = Vec::with_capacity(parameters.len());

        for (index, parameter) in parameters.iter().enumerate() {
            let mut parameter = parameter.clone();
            // `**kwargs: Unpack[T]` defers expansion until `T` is solved, which only works when
            // `T` is solved from the keyword arguments themselves. If another parameter also
            // mentions `T`, that one decides `T` before these keywords are matched, and the
            // deferred parameter could never be re-checked against it. Drop the deferral so the
            // shape is reported as unsupported instead of silently going unchecked.
            if parameter
                .annotated_type()
                .is_typed_dict_bounded_typevar(db, env)
                && Self::typevar_used_by_another_parameter(db, env, &parameters, index)
            {
                parameter.annotation_kind = ParameterAnnotationKind::Normal;
            }
            if let Some(unpacked_typed_dict) = parameter.unpacked_typed_dict(db) {
                Self::push_unpacked_typed_dict(db, &mut value, &parameter, unpacked_typed_dict);
            } else if let Some(unpacked_protocol) = parameter.unpacked_protocol(db) {
                Self::push_unpacked_protocol(db, env, &mut value, unpacked_protocol);
            } else {
                value.push(parameter);
            }
        }

        Self::from_normalized(db, value, is_gradual_pair)
    }

    /// Whether the type variable annotating `parameters[index]` also appears in another
    /// parameter's annotation.
    fn typevar_used_by_another_parameter(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        parameters: &[Parameter<'db>],
        index: usize,
    ) -> bool {
        let Type::TypeVar(typevar) = parameters[index].annotated_type() else {
            return false;
        };
        let identity = typevar.identity(db);
        parameters.iter().enumerate().any(|(other_index, other)| {
            other_index != index
                && any_over_type(
                    db,
                    env,
                    other.annotated_type(),
                    false,
                    |ty| matches!(ty, Type::TypeVar(other) if other.identity(db) == identity),
                )
        })
    }

    fn push_unpacked_typed_dict(
        db: &'db dyn Db,
        value: &mut Vec<Parameter<'db>>,
        parameter: &Parameter<'db>,
        unpacked_typed_dict: TypedDictType<'db>,
    ) {
        let kwargs_name = parameter
            .name()
            .expect("keyword variadic parameter always has a name")
            .clone();

        // The schema already has unique keys. Only parameters preceding `**kwargs`
        // can shadow a field.
        let preceding = value.len();
        for (name, field) in unpacked_typed_dict.items(db) {
            if value[..preceding]
                .iter()
                .any(|existing| existing.callable_by_name(name.as_str()))
            {
                continue;
            }

            value.push(
                Parameter::keyword_only(name.clone())
                    .with_annotated_type(field.declared_ty)
                    .with_optional_default_type((!field.is_required()).then_some(Type::unknown()))
                    .with_definition(field.first_declaration())
                    .with_source_parameter_index(parameter.source_parameter_index()),
            );
        }

        if let Some(extra_items) = unpacked_typed_dict.openness(db).effective_extra_items() {
            value.push(
                Parameter::keyword_variadic(kwargs_name)
                    .with_annotated_type(extra_items.declared_ty)
                    .with_source_parameter_index(parameter.source_parameter_index()),
            );
        }
    }

    /// basedpython: expand `(**P) -> R` — each of the protocol's data members becomes a
    /// required keyword-only parameter. Methods are skipped: they describe how the value
    /// behaves, not a keyword a caller can pass. Unlike a `TypedDict`, a protocol's members
    /// are ordered by name rather than by declaration, which is immaterial for parameters
    /// that can only be passed by keyword
    fn push_unpacked_protocol(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        value: &mut Vec<Parameter<'db>>,
        unpacked_protocol: ProtocolInstanceType<'db>,
    ) {
        let members = Type::ProtocolInstance(unpacked_protocol)
            .protocol_data_members(db, env)
            .unwrap_or_default();
        for (name, ty) in members {
            if value
                .iter()
                .any(|existing| existing.callable_by_name(name.as_str()))
            {
                continue;
            }
            value.push(Parameter::keyword_only(name).with_annotated_type(ty));
        }
    }

    /// `is_gradual_pair` is whether `*args` and `**kwargs` that are both of a dynamic type stand
    /// for `...`
    fn from_normalized(db: &'db dyn Db, value: Vec<Parameter<'db>>, is_gradual_pair: bool) -> Self {
        let mut kind = ParametersKind::Standard;

        let variadic_param = value.iter().find_position(|param| param.is_variadic());
        // An unpacked bottom tuple admits no argument list, including the empty one.
        if let Some((_, variadic)) = variadic_param
            && variadic.has_starred_annotation()
            && variadic
                .annotated_type()
                .exact_tuple_instance_spec(db)
                .is_some_and(|tuple| tuple.has_bottom_segment())
        {
            return Self::top();
        }

        let keyword_variadic_param = value
            .iter()
            .find_position(|param| param.is_keyword_variadic());

        if let (
            Some((variadic_index, variadic)),
            Some((keyword_variadic_index, keyword_variadic)),
        ) = (variadic_param, keyword_variadic_param)
        {
            let prefix_params = value.get(..variadic_index).unwrap_or(&[]);
            let keyword_only_params = value
                .get(variadic_index + 1..keyword_variadic_index)
                .unwrap_or(&[]);

            match (variadic.annotated_type(), keyword_variadic.annotated_type()) {
                // > If the input signature in a function definition includes both a `*args` and
                // > `**kwargs` parameter and both are typed as Any (explicitly or implicitly
                // > because it has no annotation), a type checker should treat this as the
                // > equivalent of `...`. Any other parameters in the signature are unaffected and
                // > are retained as part of the signature.
                //
                // https://typing.python.org/en/latest/spec/callables.html#meaning-of-in-callable
                (Type::Dynamic(_), Type::Dynamic(_)) if is_gradual_pair => {
                    if keyword_only_params.is_empty()
                        && !prefix_params.is_empty()
                        && prefix_params.iter().all(Parameter::is_positional_only)
                    {
                        kind = ParametersKind::Concatenate(ConcatenateTail::Gradual);
                    } else {
                        kind = ParametersKind::Gradual;
                    }
                }

                // > A function declared as
                // > `def inner(a: A, b: B, *args: P.args, **kwargs: P.kwargs) -> R`
                // > has type `Callable[Concatenate[A, B, P], R]`. Placing keyword-only parameters
                // > between the `*args` and `**kwargs` is forbidden.
                //
                // https://typing.python.org/en/latest/spec/generics.html#id5
                (Type::TypeVar(variadic_typevar), Type::TypeVar(keyword_variadic_typevar))
                    if keyword_only_params.is_empty() =>
                {
                    if let (Some(ParamSpecAttrKind::Args), Some(ParamSpecAttrKind::Kwargs)) = (
                        variadic_typevar.paramspec_attr(db),
                        keyword_variadic_typevar.paramspec_attr(db),
                    ) {
                        let typevar = variadic_typevar.without_paramspec_attr(db);
                        if typevar.is_same_typevar_as(
                            db,
                            keyword_variadic_typevar.without_paramspec_attr(db),
                        ) {
                            if prefix_params.is_empty() {
                                kind = ParametersKind::ParamSpec(typevar);
                            } else if prefix_params.iter().all(Parameter::is_positional) {
                                // TODO: Currently, we accept both positional-only and
                                // positional-or-keyword parameter but we should raise a warning to
                                // let users know that these parameters should be positional-only
                                kind = ParametersKind::Concatenate(ConcatenateTail::ParamSpec(
                                    typevar,
                                ));
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        Self::new(value, kind)
    }

    /// Create an empty parameter list.
    pub(crate) fn empty() -> Self {
        // Binding a receiver often leaves no parameters. Give each worker its own empty list
        // so that cloning these signatures does not contend on one shared reference count.
        thread_local! {
            static EMPTY: Parameters<'static> = Parameters {
                data: Arc::new(ParametersData {
                    value: Box::default(),
                    kind: ParametersKind::Standard,
                }),
            };
        }
        EMPTY.with(Clone::clone)
    }

    /// Create a standard parameter list without inferring its kind or normalizing annotations.
    pub(crate) fn standard(parameters: impl IntoIterator<Item = Parameter<'db>>) -> Self {
        Self::new(
            parameters.into_iter().collect::<Box<[_]>>(),
            ParametersKind::Standard,
        )
    }

    pub(crate) fn as_slice(&self) -> &[Parameter<'db>] {
        &self.data.value
    }

    pub(crate) fn kind(&self) -> ParametersKind<'db> {
        self.data.kind
    }

    /// Return a copy of this parameter list with the given prefix parameters.
    fn with_prefix(&self, prefix_parameters: impl IntoIterator<Item = Parameter<'db>>) -> Self {
        let mut prefix_parameters = prefix_parameters.into_iter().collect::<Vec<_>>();
        if prefix_parameters.is_empty() {
            return self.clone();
        }

        let kind = match self.data.kind {
            ParametersKind::Standard => ParametersKind::Standard,
            ParametersKind::Gradual
                if prefix_parameters.iter().all(Parameter::is_positional_only)
                    && matches!(
                        self.data.value.as_ref(),
                        [variadic, keyword_variadic]
                            if variadic.is_variadic()
                                && keyword_variadic.is_keyword_variadic()
                    ) =>
            {
                ParametersKind::Concatenate(ConcatenateTail::Gradual)
            }
            ParametersKind::Gradual => ParametersKind::Gradual,
            ParametersKind::ParamSpec(typevar) => {
                ParametersKind::Concatenate(ConcatenateTail::ParamSpec(typevar))
            }
            ParametersKind::Concatenate(tail) => ParametersKind::Concatenate(tail),
            ParametersKind::ParamSpecWithSuffix(typevar)
                if prefix_parameters.iter().all(Parameter::is_positional) =>
            {
                ParametersKind::ParamSpecWithSuffix(typevar)
            }
            ParametersKind::ParamSpecWithSuffix(_) => ParametersKind::Standard,
            ParametersKind::Top => ParametersKind::Top,
        };

        prefix_parameters.extend(self.iter().cloned());
        Self::new(prefix_parameters, kind)
    }

    /// Rebuild this parameter list after transforming its existing parameters.
    ///
    /// Unlike [`Self::from_annotation`], this preserves the provenance of the original parameter
    /// list instead of inferring a new kind from the transformed annotation types. Structural
    /// kinds are normalized when a transformation removes or rearranges their tail parameters.
    fn with_transformed_parameters(
        &self,
        parameters: impl IntoIterator<Item = Parameter<'db>>,
    ) -> Self {
        let parameters = parameters.into_iter().collect::<Box<[_]>>();
        let variadic_index = parameters.iter().position(Parameter::is_variadic);
        let keyword_variadic_index = parameters.iter().position(Parameter::is_keyword_variadic);

        let kind = match self.data.kind {
            ParametersKind::Standard => ParametersKind::Standard,
            ParametersKind::Gradual
                if variadic_index.is_some() && keyword_variadic_index.is_some() =>
            {
                ParametersKind::Gradual
            }
            ParametersKind::Gradual => ParametersKind::Standard,
            ParametersKind::Top => ParametersKind::Top,
            ParametersKind::ParamSpec(typevar) => {
                if matches!((variadic_index, keyword_variadic_index), (Some(0), Some(1)))
                    && parameters.len() == 2
                {
                    ParametersKind::ParamSpec(typevar)
                } else {
                    ParametersKind::Standard
                }
            }
            ParametersKind::Concatenate(tail) => {
                let Some(variadic_index) = variadic_index else {
                    return Self::standard(parameters);
                };
                let Some(keyword_variadic_index) = keyword_variadic_index else {
                    return Self::standard(parameters);
                };
                let prefix = &parameters[..variadic_index];
                let has_adjacent_tail = keyword_variadic_index == variadic_index + 1;

                match tail {
                    ConcatenateTail::Gradual => {
                        if has_adjacent_tail
                            && !prefix.is_empty()
                            && prefix.iter().all(Parameter::is_positional_only)
                        {
                            ParametersKind::Concatenate(tail)
                        } else {
                            ParametersKind::Gradual
                        }
                    }
                    ConcatenateTail::ParamSpec(typevar) if has_adjacent_tail => {
                        if prefix.is_empty() {
                            ParametersKind::ParamSpec(typevar)
                        } else if prefix.iter().all(Parameter::is_positional) {
                            ParametersKind::Concatenate(tail)
                        } else {
                            ParametersKind::Standard
                        }
                    }
                    ConcatenateTail::ParamSpec(_) => ParametersKind::Standard,
                }
            }
            ParametersKind::ParamSpecWithSuffix(typevar) => {
                match (variadic_index, keyword_variadic_index) {
                    (Some(variadic_index), Some(keyword_variadic_index))
                        if keyword_variadic_index + 1 == parameters.len()
                            && parameters[..variadic_index]
                                .iter()
                                .all(Parameter::is_positional)
                            && parameters[variadic_index + 1..keyword_variadic_index]
                                .iter()
                                .all(Parameter::is_keyword_only) =>
                    {
                        match (variadic_index, keyword_variadic_index - variadic_index) {
                            (0, 1) => ParametersKind::ParamSpec(typevar),
                            (_, 1) => {
                                ParametersKind::Concatenate(ConcatenateTail::ParamSpec(typevar))
                            }
                            _ => ParametersKind::ParamSpecWithSuffix(typevar),
                        }
                    }
                    _ => ParametersKind::Standard,
                }
            }
        };

        Self::new(parameters, kind)
    }

    /// Return a copy of this parameter list without its first parameter.
    ///
    /// Removing the only prefix parameter from a `Concatenate` form leaves the tail as a plain
    /// gradual or `ParamSpec` parameter list.
    pub(crate) fn without_first(&self) -> Self {
        self.with_transformed_parameters(self.iter().skip(1).cloned())
    }

    /// Returns whether the parameter list contains a gradual variadic pair.
    pub(crate) fn is_gradual(&self) -> bool {
        matches!(
            self.data.kind,
            ParametersKind::Gradual | ParametersKind::Concatenate(ConcatenateTail::Gradual)
        )
    }

    /// Returns whether the entire parameter list is gradual, with no fixed parameters.
    pub(crate) fn is_fully_gradual(&self) -> bool {
        self.kind() == ParametersKind::Gradual && self.len() == 2
    }

    fn without_variadics(&self) -> Self {
        Self::standard(
            self.iter()
                .filter(|param| !param.is_variadic() && !param.is_keyword_variadic())
                .cloned(),
        )
    }

    fn with_unrestricted_variadics(&self) -> Self {
        Self::standard(self.iter().cloned().map(|param| {
            if param.is_variadic() || param.is_keyword_variadic() {
                param.with_annotated_type(Type::object())
            } else {
                param
            }
        }))
    }

    /// whether this parameter list's `*args` takes no positional argument at all: an
    /// `*args: Never` with no positional parameter after it. this is how a basedpython
    /// keyword-variadic pack spells its absent positional half
    fn has_empty_variadic(&self, db: &'db dyn Db) -> bool {
        self.variadic().is_some_and(|(index, variadic)| {
            !variadic.has_starred_annotation()
                && variadic.annotated_type().resolve_type_alias(db).is_never()
                && !self.as_slice()[index + 1..]
                    .iter()
                    .any(Parameter::is_positional)
        })
    }

    fn has_unrestricted_variadics(&self, db: &'db dyn Db) -> bool {
        let is_object = |(_, parameter): (usize, &Parameter<'db>)| {
            parameter
                .annotated_type()
                .resolve_type_alias(db)
                .is_object()
        };
        self.variadic().is_some_and(is_object) && self.keyword_variadic().is_some_and(is_object)
    }

    /// Returns whether the parameter list is an infinite union of signatures, which no call
    /// satisfies all of. It may have fixed parameters that every one of them starts with.
    pub(crate) fn is_top(&self) -> bool {
        matches!(self.data.kind, ParametersKind::Top)
    }

    /// Returns whether this is the union of all parameter lists, with no fixed parameters.
    pub(crate) fn is_fully_top(&self) -> bool {
        self.is_top() && self.len() == 2
    }

    /// Returns the parameters that every signature of [top parameters](Self::top) starts with, or
    /// `None` if this is not a list of top parameters.
    pub(crate) fn fixed_before_top(&self) -> Option<&[Parameter<'db>]> {
        // the last two are the `*args` and `**kwargs` that stand for any parameter list
        self.is_top()
            .then(|| &self.data.value[..self.data.value.len().saturating_sub(2)])
    }

    /// Return the parameters that every signature of [`Self::top`] parameters after `fixed` has.
    pub(crate) fn top_after(fixed: impl IntoIterator<Item = Parameter<'db>>) -> Self {
        Self::top().with_prefix(fixed)
    }

    /// Returns whether this is the bottom parameter list, `(*args: object, **kwargs: object)`,
    /// which accepts every call.
    pub(crate) fn is_bottom(&self) -> bool {
        // `Parameters::top()` stores the same parameter list, but `ParametersKind::Top`
        // makes it reject every call. Bottom parameters use `ParametersKind::Standard`,
        // so check the kind before checking the parameter types.
        self.is_standard()
            && matches!(
                self.as_slice(),
                [variadic, keyword_variadic]
                    if variadic.is_variadic()
                        && variadic.annotated_type().is_object()
                        && keyword_variadic.is_keyword_variadic()
                        && keyword_variadic.annotated_type().is_object()
            )
    }

    /// Returns `true` if the parameters are a standard parameter list (not gradual, top,
    /// `ParamSpec`, or `Concatenate`).
    pub(crate) fn is_standard(&self) -> bool {
        matches!(self.data.kind, ParametersKind::Standard)
    }

    /// Returns the bound `ParamSpec` type variable if the parameter list is exactly `P`.
    ///
    /// For either `P` or `Concatenate[<prefix-params>, P]`, use [`as_paramspec_with_prefix`].
    ///
    /// [`as_paramspec_with_prefix`]: Self::as_paramspec_with_prefix
    pub(crate) fn as_paramspec(&self) -> Option<BoundTypeVarInstance<'db>> {
        match self.data.kind {
            ParametersKind::ParamSpec(bound_typevar) => Some(bound_typevar),
            _ => None,
        }
    }

    /// Returns the prefix parameters and bound `ParamSpec` if this parameter list is either `P` or
    /// `Concatenate[<prefix-params>, P]`.
    ///
    /// For the narrower bare-`P` case, use [`as_paramspec`].
    ///
    /// [`as_paramspec`]: Self::as_paramspec
    pub(crate) fn as_paramspec_with_prefix<'a>(
        &'a self,
    ) -> Option<(&'a [Parameter<'db>], BoundTypeVarInstance<'db>)> {
        match self.data.kind {
            ParametersKind::ParamSpec(typevar) => Some((&[], typevar)),
            ParametersKind::Concatenate(ConcatenateTail::ParamSpec(typevar)) => Some((
                &self.data.value[..self.data.value.len().saturating_sub(2)],
                typevar,
            )),
            _ => None,
        }
    }

    /// Return todo parameters: (*args: Todo, **kwargs: Todo)
    pub(crate) fn todo() -> Self {
        Self::new(
            [
                Parameter::variadic(Name::new_static("args"))
                    .with_annotated_type(todo_type!("todo signature *args")),
                Parameter::keyword_variadic(Name::new_static("kwargs"))
                    .with_annotated_type(todo_type!("todo signature **kwargs")),
            ],
            ParametersKind::Gradual,
        )
    }

    /// Return parameters that represents a gradual form using `...` as the only parameter.
    ///
    /// Internally, this is represented as `(*Any, **Any)` that accepts parameters of type [`Any`].
    ///
    /// [`Any`]: DynamicType::Any
    pub(crate) fn gradual_form() -> Self {
        Self::new(
            [
                Parameter::variadic(Name::new_static("args"))
                    .with_annotated_type(Type::Dynamic(DynamicType::Any)),
                Parameter::keyword_variadic(Name::new_static("kwargs"))
                    .with_annotated_type(Type::Dynamic(DynamicType::Any)),
            ],
            ParametersKind::Gradual,
        )
    }

    pub(crate) fn paramspec(db: &'db dyn Db, typevar: BoundTypeVarInstance<'db>) -> Self {
        Self::new(
            [
                Parameter::variadic(Name::new_static("args"))
                    .with_annotated_type(Self::pack_positional_type(db, typevar)),
                Parameter::keyword_variadic(Name::new_static("kwargs")).with_annotated_type(
                    Type::TypeVar(typevar.with_paramspec_attr(db, ParamSpecAttrKind::Kwargs)),
                ),
            ],
            ParametersKind::ParamSpec(typevar),
        )
    }

    /// the type of the `*args` parameter that stands for `typevar`'s positional parameters:
    /// `P.args` for a `ParamSpec`. basedpython's keyword-variadic pack has no positional
    /// parameters, so its `*args` takes nothing
    fn pack_positional_type(db: &'db dyn Db, typevar: BoundTypeVarInstance<'db>) -> Type<'db> {
        if typevar.is_keyword_variadic(db) {
            Type::Never
        } else {
            Type::TypeVar(typevar.with_paramspec_attr(db, ParamSpecAttrKind::Args))
        }
    }

    /// Create a parameter list representing a `Concatenate` form with the given prefix parameters
    /// and the tail (either gradual or a `ParamSpec`).
    ///
    /// Internally, this is represented as either:
    /// - `(<prefix_params>, /, *args: Any, **kwargs: Any)` for the gradual form, or
    /// - `(<prefix_params>, /, *args: P.args, **kwargs: P.kwargs)` for the `ParamSpec` form.
    pub(crate) fn concatenate(
        db: &'db dyn Db,
        mut prefix_params: Vec<Parameter<'db>>,
        concatenate_tail: ConcatenateTail<'db>,
    ) -> Self {
        let (args_type, kwargs_type) = match concatenate_tail {
            ConcatenateTail::Gradual => (Type::any(), Type::any()),
            ConcatenateTail::ParamSpec(typevar) => (
                Self::pack_positional_type(db, typevar),
                Type::TypeVar(typevar.with_paramspec_attr(db, ParamSpecAttrKind::Kwargs)),
            ),
        };
        prefix_params.extend([
            Parameter::variadic(Name::new_static("args")).with_annotated_type(args_type),
            Parameter::keyword_variadic(Name::new_static("kwargs"))
                .with_annotated_type(kwargs_type),
        ]);
        Self::new(prefix_params, ParametersKind::Concatenate(concatenate_tail))
    }

    /// basedpython: the parameters of `(T1, …, **P, k: K, …)`, those `P` stands for after the
    /// positional `prefix_params`, with the keyword-only `suffix_params` added to them
    ///
    /// an empty suffix leaves the pack or `Concatenate` form it adds to
    pub(crate) fn paramspec_with_suffix(
        db: &'db dyn Db,
        prefix_params: Vec<Parameter<'db>>,
        typevar: BoundTypeVarInstance<'db>,
        suffix_params: impl IntoIterator<Item = Parameter<'db>>,
    ) -> Self {
        let suffix_params: Vec<Parameter<'db>> = suffix_params.into_iter().collect();
        if suffix_params.is_empty() {
            return if prefix_params.is_empty() {
                Self::paramspec(db, typevar)
            } else {
                Self::concatenate(db, prefix_params, ConcatenateTail::ParamSpec(typevar))
            };
        }
        let mut parameters = prefix_params;
        parameters.push(
            Parameter::variadic(Name::new_static("args"))
                .with_annotated_type(Self::pack_positional_type(db, typevar)),
        );
        parameters.extend(suffix_params);
        parameters.push(
            Parameter::keyword_variadic(Name::new_static("kwargs")).with_annotated_type(
                Type::TypeVar(typevar.with_paramspec_attr(db, ParamSpecAttrKind::Kwargs)),
            ),
        );
        Self::new(parameters, ParametersKind::ParamSpecWithSuffix(typevar))
    }

    /// basedpython: the prefix, the `ParamSpec` and the keyword-only suffix of a
    /// [`ParametersKind::ParamSpecWithSuffix`] list
    pub(crate) fn as_paramspec_with_suffix<'a>(
        &'a self,
    ) -> Option<(
        &'a [Parameter<'db>],
        BoundTypeVarInstance<'db>,
        &'a [Parameter<'db>],
    )> {
        let ParametersKind::ParamSpecWithSuffix(typevar) = self.data.kind else {
            return None;
        };
        let (variadic_index, _) = self.variadic()?;
        let (_, rest) = self.as_slice().split_last()?;
        Some((
            &rest[..variadic_index],
            typevar,
            rest.get(variadic_index + 1..)?,
        ))
    }

    /// basedpython: the prefix, the `ParamSpec` and the keyword-only suffix of a parameter list
    /// that is `P`, `Concatenate[<prefix-params>, P]`, or one of those with keyword-only
    /// parameters added, `(<prefix-params>, **P, <suffix-params>)`. the suffix is empty for the
    /// first two
    pub(crate) fn as_paramspec_with_prefix_and_suffix<'a>(
        &'a self,
    ) -> Option<(
        &'a [Parameter<'db>],
        BoundTypeVarInstance<'db>,
        &'a [Parameter<'db>],
    )> {
        self.as_paramspec_with_prefix()
            .map(|(prefix, paramspec)| (prefix, paramspec, &[][..]))
            .or_else(|| self.as_paramspec_with_suffix())
    }

    /// basedpython: the `ParamSpec` form of a `def`'s parameter list that writes keyword-only
    /// parameters between `*args: P.args` and `**kwargs: P.kwargs`, which a `.by` file may:
    /// `def f(*args: P.args, k: K, **kwargs: P.kwargs)` is `(**P, k: K)`. any other list is
    /// returned as it is
    fn with_recognised_paramspec_suffix(self, db: &'db dyn Db) -> Self {
        if !self.is_standard() {
            return self;
        }
        let Some((variadic_index, variadic)) = self.variadic() else {
            return self;
        };
        let Some((keyword_variadic, rest)) = self.as_slice().split_last() else {
            return self;
        };
        let (Type::TypeVar(args), Type::TypeVar(kwargs)) =
            (variadic.annotated_type(), keyword_variadic.annotated_type())
        else {
            return self;
        };
        if args.paramspec_attr(db) != Some(ParamSpecAttrKind::Args)
            || kwargs.paramspec_attr(db) != Some(ParamSpecAttrKind::Kwargs)
        {
            return self;
        }
        let typevar = kwargs.without_paramspec_attr(db);
        let prefix = &rest[..variadic_index];
        let suffix = &rest[variadic_index + 1..];
        if keyword_variadic.is_keyword_variadic()
            && args
                .without_paramspec_attr(db)
                .is_same_typevar_as(db, typevar)
            && prefix.iter().all(Parameter::is_positional)
            && !suffix.is_empty()
            && suffix.iter().all(Parameter::is_keyword_only)
        {
            Self::new(
                self.as_slice(),
                ParametersKind::ParamSpecWithSuffix(typevar),
            )
        } else {
            self
        }
    }

    /// basedpython: this parameter list with no `local` / `once` modifier on any parameter
    fn without_borrows(&self) -> Self {
        if !self.iter().any(|parameter| parameter.borrow().is_borrow()) {
            return self.clone();
        }
        self.with_transformed_parameters(
            self.iter()
                .map(|parameter| parameter.clone().with_borrow(ParameterBorrow::None)),
        )
    }

    /// basedpython: this parameter list with the keyword-only `suffix_params` added, ahead of
    /// a `**kwargs` it ends with: the parameters a `ParamSpec` captured, with those written after
    /// it in `(**P, k: K)`. a suffix parameter whose name the list already takes is left out:
    /// the call that solved the `ParamSpec` reports it
    fn with_keyword_suffix(
        &self,
        db: &'db dyn Db,
        suffix_params: impl IntoIterator<Item = Parameter<'db>>,
    ) -> Self {
        let suffix_params: Vec<Parameter<'db>> = suffix_params
            .into_iter()
            .filter(|suffix| {
                suffix
                    .keyword_name()
                    .is_none_or(|name| !self.iter().any(|p| p.keyword_name() == Some(name)))
            })
            .collect();
        if suffix_params.is_empty() {
            return self.clone();
        }
        // a `Concatenate` or `ParamSpec` form the pack was solved to stays one, with the suffix
        // added
        if let Some((prefix, paramspec, own_suffix)) = self.as_paramspec_with_prefix_and_suffix() {
            return Self::paramspec_with_suffix(
                db,
                prefix.to_vec(),
                paramspec,
                own_suffix.iter().cloned().chain(suffix_params),
            );
        }
        let mut parameters = self.as_slice().to_vec();
        let keyword_variadic = parameters.pop_if(|parameter| parameter.is_keyword_variadic());
        parameters.extend(suffix_params);
        parameters.extend(keyword_variadic);
        self.with_transformed_parameters(parameters)
    }

    /// basedpython: the names of the keyword-only `suffix_params` that the parameters a
    /// `ParamSpec` was solved to already take, which the suffix can't add a second time
    pub(crate) fn keyword_suffix_collisions<'a>(
        &'a self,
        suffix_params: &'a [Parameter<'db>],
    ) -> impl Iterator<Item = &'a Name> + 'a {
        suffix_params.iter().filter_map(|suffix| {
            let name = suffix.keyword_name()?;
            self.iter()
                .any(|parameter| parameter.keyword_name() == Some(name))
                .then_some(name)
        })
    }

    /// Return parameters that represents an unknown list of parameters.
    ///
    /// Internally, this is represented as `(*Unknown, **Unknown)` that accepts parameters of type
    /// [`Unknown`].
    ///
    /// [`Unknown`]: crate::types::DynamicType::Unknown
    pub(crate) fn unknown() -> Self {
        Self::new(
            [
                Parameter::variadic(Name::new_static("args"))
                    .with_annotated_type(Type::Dynamic(DynamicType::Unknown)),
                Parameter::keyword_variadic(Name::new_static("kwargs"))
                    .with_annotated_type(Type::Dynamic(DynamicType::Unknown)),
            ],
            ParametersKind::Gradual,
        )
    }

    /// Return parameters that represents `(*args: object, **kwargs: object)`, the bottom signature
    /// (accepts any call, so subtype of all other signatures.)
    pub(crate) fn bottom() -> Self {
        Self::new(
            [
                Parameter::variadic(Name::new_static("args")).with_annotated_type(Type::object()),
                Parameter::keyword_variadic(Name::new_static("kwargs"))
                    .with_annotated_type(Type::object()),
            ],
            ParametersKind::Standard,
        )
    }

    /// basedpython: `(**kwargs: object)`, which accepts every call that passes only keyword
    /// arguments, and so every call a keyword-variadic pack allows
    pub(crate) fn keyword_bottom() -> Self {
        Self::standard([Parameter::keyword_variadic(Name::new_static("kwargs"))
            .with_annotated_type(Type::object())])
    }

    /// basedpython: the keyword-only parameter list a keyword-variadic pack takes from these
    /// parameters: the part of them a call with keyword arguments alone reaches. a
    /// positional-or-keyword parameter is passed by its keyword, and the positional-only ones and
    /// the `*args` are never passed. a list a keyword call cannot satisfy, one with a required
    /// positional-only parameter, still projects, and is then rejected where it is checked
    /// against the arrow the pack was solved for
    ///
    /// ```by
    /// class B[**K]:
    ///     def __init__(self, callback: (**K) -> int) -> None: ...
    ///
    /// def f(a: int = 0, /, b: str = "", *args: int) -> int: ...
    ///
    /// B(f)  # `K` is `(*, b: str = "")`
    /// ```
    fn keyword_projection(
        &self,
        db: &'db dyn Db,
        generic_context: Option<GenericContext<'db>>,
    ) -> Self {
        match self.kind() {
            // `...` says nothing about which keywords it takes
            ParametersKind::Gradual if self.len() == 2 => self.clone(),
            ParametersKind::Top => Self::top(),
            ParametersKind::Standard
            | ParametersKind::Gradual
            | ParametersKind::Concatenate(ConcatenateTail::Gradual) => {
                let parameters: Vec<_> =
                    self.iter()
                        .filter_map(|parameter| match parameter.kind() {
                            ParameterKind::PositionalOnly { .. }
                            | ParameterKind::Variadic { .. } => None,
                            ParameterKind::PositionalOrKeyword { .. } => {
                                parameter.clone().into_keyword_only()
                            }
                            ParameterKind::KeywordOnly { .. }
                            | ParameterKind::KeywordVariadic { .. } => Some(parameter.clone()),
                        })
                        .collect();
                // what is left of `(*args: int, **kwargs: **J)` is the pack `J` itself. a function
                // generic in `J` keeps the written form, which a call to it solves `J` from
                if let [keyword_variadic] = parameters.as_slice()
                    && let Some(pack) = keyword_variadic.unpacked_keyword_pack(db)
                    && generic_context
                        .is_none_or(|context| !context.contains(db, pack.identity(db)))
                {
                    return Self::paramspec(db, pack);
                }
                Self::standard(parameters)
            }
            // the parameters before the tail are positional, so a keyword call reaches only the
            // tail
            ParametersKind::ParamSpec(typevar)
            | ParametersKind::Concatenate(ConcatenateTail::ParamSpec(typevar))
                if typevar.is_keyword_variadic(db) =>
            {
                Self::paramspec(db, typevar)
            }
            ParametersKind::ParamSpecWithSuffix(typevar) if typevar.is_keyword_variadic(db) => {
                let suffix = self
                    .as_paramspec_with_suffix()
                    .map(|(_, _, suffix)| suffix.to_vec())
                    .unwrap_or_default();
                Self::paramspec_with_suffix(db, Vec::new(), typevar, suffix)
            }
            // nothing says which keywords a `ParamSpec` accepts
            ParametersKind::ParamSpec(_)
            | ParametersKind::Concatenate(_)
            | ParametersKind::ParamSpecWithSuffix(_) => Self::empty(),
        }
    }

    /// Return the "top" parameters (infinite union of all possible parameters), which cannot
    /// accept any call, since there is no possible call that satisfies all possible parameter
    /// signatures. This is not `(*Never, **Never)`, which is equivalent to no parameters at all
    /// and still accepts the empty call `()`; it has to be represented instead as a special
    /// `ParametersKind`.
    pub(crate) fn top() -> Self {
        Self::new(
            // We always emit `called-top-callable` for any call to the top callable (based on the
            // `kind` below), so we otherwise give it the most permissive signature`(*object,
            // **object)`, so that we avoid emitting any other errors about arity mismatches.
            [
                Parameter::variadic(Name::new_static("args")).with_annotated_type(Type::object()),
                Parameter::keyword_variadic(Name::new_static("kwargs"))
                    .with_annotated_type(Type::object()),
            ],
            ParametersKind::Top,
        )
    }

    #[expect(clippy::too_many_arguments)]
    fn from_parameters(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        index: &SemanticIndex<'db>,
        parameters: &ast::Parameters,
        has_implicitly_positional_first_parameter: bool,
        lowered: Option<&LoweredParameters>,
        reading: GradualReading,
        annotation: &impl Fn(&ast::Expr) -> (Type<'db>, TypeExpressionFlags),
    ) -> Self {
        let ast::Parameters {
            posonlyargs,
            args,
            vararg,
            kwonlyargs,
            kwarg,
            range: _,
            node_index: _,
        } = parameters;

        let default_type = |param: &ast::ParameterWithDefault| {
            param.default().map(|_| {
                ParameterDefault::Deferred(index.expect_single_definition(db, &param.parameter))
            })
        };

        let pos_only_param = |param: &ast::ParameterWithDefault| {
            Parameter::from_node_and_kind(
                db,
                env,
                index,
                annotation,
                &param.parameter,
                ParameterKind::PositionalOnly {
                    // basedpython: a destructuring parameter is named by a
                    // synthetic binder. Leaving it out is what keeps that name
                    // out of a diagnostic nobody could act on
                    name: match param.parameter.pattern {
                        Some(_) => None,
                        None => Some(param.parameter.name.id.clone()),
                    },
                    default_type: default_type(param),
                },
            )
        };

        let mut positional_only: Vec<Parameter> = posonlyargs.iter().map(pos_only_param).collect();

        // basedpython: a trailing lambda block's whole parameter list is the one
        // implicit `it`, which the semantic index declares only when the block's
        // callback passes an argument for it. the node stays in the AST either
        // way, for the runtime default the lowering emits, but an undeclared
        // parameter has no definition to build from and is not part of the
        // signature either. the range test keeps every written parameter off
        // this path
        let args = match &args[..] {
            [only]
                if only.parameter.range.is_empty()
                    && index.try_definition(db, &only.parameter).is_none() =>
            {
                &[]
            }
            args => args,
        };

        let mut pos_or_keyword_iter = args.iter();

        // If there are no PEP-570 positional-only parameters, check for the legacy PEP-484 convention
        // for denoting positional-only parameters (parameters that start with `__` and do not end with `__`)
        if positional_only.is_empty() {
            let pos_or_keyword_iter = pos_or_keyword_iter.by_ref();

            if has_implicitly_positional_first_parameter {
                positional_only.extend(pos_or_keyword_iter.next().map(pos_only_param));
            }

            positional_only.extend(
                pos_or_keyword_iter
                    .peeking_take_while(|param| param.uses_pep_484_positional_only_convention())
                    .map(pos_only_param),
            );
        }

        let positional_or_keyword = pos_or_keyword_iter.map(|arg| {
            // basedpython: a destructuring parameter is named by a synthetic
            // binder no call site can write, so it is positional-only
            if arg.parameter.pattern.is_some() {
                return pos_only_param(arg);
            }
            Parameter::from_node_and_kind(
                db,
                env,
                index,
                annotation,
                &arg.parameter,
                ParameterKind::PositionalOrKeyword {
                    name: arg.parameter.name.id.clone(),
                    default_type: default_type(arg),
                },
            )
        });

        let variadic = vararg.as_ref().map(|arg| {
            Parameter::from_node_and_kind(
                db,
                env,
                index,
                annotation,
                arg,
                ParameterKind::Variadic {
                    name: arg.name.id.clone(),
                },
            )
        });

        let keyword_only = kwonlyargs.iter().map(|arg| {
            Parameter::from_node_and_kind(
                db,
                env,
                index,
                annotation,
                &arg.parameter,
                ParameterKind::KeywordOnly {
                    name: arg.parameter.name.id.clone(),
                    default_type: default_type(arg),
                },
            )
        });

        let keywords = kwarg.as_ref().map(|arg| {
            Parameter::from_node_and_kind(
                db,
                env,
                index,
                annotation,
                arg,
                ParameterKind::KeywordVariadic {
                    name: arg.name.id.clone(),
                },
            )
        });

        let parameters: Vec<Parameter<'db>> = positional_only
            .into_iter()
            .chain(positional_or_keyword)
            .chain(variadic)
            .chain(keyword_only)
            .chain(keywords)
            .enumerate()
            .map(|(index, parameter)| parameter.with_source_parameter_index(Some(index)))
            .collect();

        // basedpython: a parameter list that repeats `_` takes the names and kinds the
        // lowering writes it with, so a call is checked against the python it runs as
        let parameters = match lowered {
            Some(lowered) => lowered.apply(parameters),
            None => parameters,
        };

        Self::from_written(db, env, reading, parameters)
    }

    fn apply_type_mapping_impl<'a>(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        type_mapping: &TypeMapping<'a, 'db>,
        tcx: TypeContext<'db>,
        visitor: &ApplyTypeMappingVisitor<'_, 'db>,
    ) -> Self {
        let kind = if let TypeMapping::Materialize(materialization_kind) = type_mapping
            && self.is_gradual()
        {
            match materialization_kind {
                // A gradual tail may require additional arguments, so no call is guaranteed.
                MaterializationKind::Top if self.is_fully_gradual() => return Self::top(),
                MaterializationKind::Top => {
                    let type_mapping = type_mapping.flip();
                    return Self::new(
                        self.iter()
                            .map(|param| {
                                if param.is_variadic() || param.is_keyword_variadic() {
                                    param.clone().with_annotated_type(Type::object())
                                } else {
                                    param.apply_type_mapping_impl(
                                        db,
                                        env,
                                        &type_mapping,
                                        tcx,
                                        visitor,
                                    )
                                }
                            })
                            .collect::<Box<[_]>>(),
                        ParametersKind::Top,
                    );
                }
                MaterializationKind::Bottom if self.is_fully_gradual() => return Self::bottom(),
                // Materializing the parameter types below turns the gradual variadics into
                // `*object, **object` and retains any explicit parameters.
                MaterializationKind::Bottom => ParametersKind::Standard,
            }
        } else if matches!(type_mapping, TypeMapping::FreshenBoundTypeVars { .. }) {
            let freshen = |paramspec| {
                Type::TypeVar(paramspec)
                    .apply_type_mapping_impl(db, env, type_mapping, tcx, visitor)
                    .as_typevar()
                    .unwrap_or(paramspec)
            };
            // The structural tail and its two component annotations identify the same ParamSpec.
            match self.data.kind {
                ParametersKind::ParamSpec(paramspec) => {
                    ParametersKind::ParamSpec(freshen(paramspec))
                }
                ParametersKind::Concatenate(ConcatenateTail::ParamSpec(paramspec)) => {
                    ParametersKind::Concatenate(ConcatenateTail::ParamSpec(freshen(paramspec)))
                }
                ParametersKind::ParamSpecWithSuffix(paramspec) => {
                    ParametersKind::ParamSpecWithSuffix(freshen(paramspec))
                }
                kind => kind,
            }
        } else {
            self.data.kind
        };

        // Parameters are in contravariant position, so we need to flip the type mapping.
        let type_mapping = type_mapping.flip();
        let mut mapped = self
            .iter()
            .map(|param| param.apply_type_mapping_impl(db, env, &type_mapping, tcx, visitor));

        // A specialization can affect only the return type. Keep sharing the parameter
        // list until the mapping changes a parameter or the kind of the list.
        let parameters = if kind != self.data.kind {
            Self::new(mapped.collect::<Box<[_]>>(), kind)
        } else if let Some((index, changed)) = mapped
            .by_ref()
            .enumerate()
            .find(|(index, parameter)| *parameter != self.data.value[*index])
        {
            let mut value = Vec::with_capacity(self.len());
            value.extend_from_slice(&self.data.value[..index]);
            value.push(changed);
            value.extend(mapped);
            Self::new(value, kind)
        } else {
            self.clone()
        };
        if matches!(type_mapping, TypeMapping::FreshenBoundTypeVars { .. })
            && let Some((_, variadic)) = parameters.variadic()
            && variadic.has_starred_annotation()
            && variadic
                .annotated_type()
                .exact_tuple_instance_spec(db)
                .is_some_and(|tuple| tuple.is_variadic())
        {
            // Resolving typevar identities does not specialize a pack. Keep its fixed boundaries
            // in the starred annotation so call binding can infer the residual tuple shape.
            parameters
        } else {
            // TODO: Make expansion an explicit operation for consumers that need it. Type
            // mappings can otherwise introduce positional suffixes after unsolved variadics,
            // which call binding does not handle correctly. This also happens when specializing
            // a class parameter unrelated to a method's pack.
            parameters.expand_starred_variadic_annotations(db)
        }
    }
    pub(crate) fn len(&self) -> usize {
        self.data.value.len()
    }

    pub(crate) fn iter(&self) -> std::slice::Iter<'_, Parameter<'db>> {
        self.data.value.iter()
    }

    /// Iterates over the `ParamSpec` bindings referenced by direct variadic component annotations.
    ///
    /// The returned bindings represent `P` itself, with the `args` or `kwargs` component removed.
    fn paramspec_component_bindings(
        &self,
        db: &'db dyn Db,
    ) -> impl Iterator<Item = BoundTypeVarInstance<'db>> + '_ {
        self.iter()
            .filter(|parameter| parameter.is_variadic() || parameter.is_keyword_variadic())
            .filter_map(move |parameter| match parameter.annotated_type() {
                Type::TypeVar(typevar)
                    if typevar.is_paramspec(db) && typevar.paramspec_attr(db).is_some() =>
                {
                    Some(typevar.without_paramspec_attr(db))
                }
                _ => None,
            })
    }

    /// Iterate initial positional parameters, not including variadic parameter, if any.
    ///
    /// For a valid signature, this will be all positional parameters. In an invalid signature,
    /// there could be non-initial positional parameters; effectively, we just won't consider those
    /// to be positional, which is fine.
    pub(crate) fn positional(&self) -> impl Iterator<Item = &Parameter<'db>> {
        self.iter().take_while(|param| param.is_positional())
    }

    /// basedpython: whether a call may pass an argument by position, as one of a method does with
    /// the receiver
    pub(super) fn accepts_a_receiver(&self) -> bool {
        self.is_gradual()
            || self.as_paramspec().is_some()
            || self
                .get(0)
                .is_some_and(|parameter| parameter.is_positional() || parameter.is_variadic())
    }

    /// Return parameter at given index, or `None` if index is out-of-range.
    pub(crate) fn get(&self, index: usize) -> Option<&Parameter<'db>> {
        self.data.value.get(index)
    }

    /// basedpython: what a call hands this list's parameter at `index` from the parameters of
    /// `other`, which it is accepted in place of: an overridden method, whose arguments an
    /// override's parameter receives, or an overload, whose arguments its implementation's
    /// parameter receives
    ///
    /// parameters correspond the way a call binds arguments to them: a positional-only parameter
    /// by its position, a keyword-only one by its name, and a positional-or-keyword one by both,
    /// so it is a counterpart only when its position and its name land on the same parameter here:
    ///
    /// ```python
    /// class A:
    ///     def f(self, a: int, b: str, /, *, k: bytes): ...
    ///
    /// class B(A):
    ///     def f(self, x, y, k): ...  # x ← a, y ← b, k ← k
    /// ```
    ///
    /// `*args` and `**kwargs` each stand for a run of arguments rather than one, so they
    /// correspond only to each other, and a parameter here that one of them also feeds is mixed.
    /// what lands in a `*args` or `**kwargs` here for want of a parameter of its own mixes with
    /// `other`'s run: `def f(self, *args)` over `def f(self, a: int, *args: str)` receives an `int`
    /// and then `str`s. a receiver the call binds rather than passes (`binds_receiver`,
    /// `other_binds_receiver`) receives no argument and has no counterpart, which is what lines
    /// a `staticmethod` up with an instance method
    fn counterpart_in<'a>(
        &self,
        index: usize,
        binds_receiver: bool,
        other: &'a Parameters<'db>,
        other_binds_receiver: bool,
    ) -> Counterpart<'a, 'db> {
        let own_offset = usize::from(binds_receiver);
        let Some(target) = index.checked_sub(own_offset) else {
            return Counterpart::Nothing;
        };
        let own: Vec<&Parameter<'db>> = self.iter().skip(own_offset).collect();
        let Some(parameter) = own.get(target) else {
            return Counterpart::Nothing;
        };
        let others: Vec<&'a Parameter<'db>> = other
            .iter()
            .skip(usize::from(other_binds_receiver))
            .collect();

        // the parameter here that a positional argument at `position`, or a keyword argument
        // `name`, lands on
        let by_position = |position: usize| {
            if own
                .get(position)
                .is_some_and(|parameter| parameter.is_positional())
            {
                Some(position)
            } else {
                own.iter().position(|parameter| parameter.is_variadic())
            }
        };
        let by_name = |name: &Name| {
            own.iter()
                .position(|parameter| parameter.callable_by_name(name))
                .or_else(|| {
                    own.iter()
                        .position(|parameter| parameter.is_keyword_variadic())
                })
        };

        let mut counterpart = None;
        for (position, candidate) in others.iter().enumerate() {
            // whether any, and whether all, of the ways to pass this parameter land here
            let (any, all) = match &candidate.kind {
                ParameterKind::PositionalOnly { .. } => {
                    let positionally = by_position(position) == Some(target);
                    (positionally, positionally)
                }
                ParameterKind::PositionalOrKeyword { name, .. } => {
                    let positionally = by_position(position) == Some(target);
                    let by_keyword = by_name(name) == Some(target);
                    (positionally || by_keyword, positionally && by_keyword)
                }
                ParameterKind::KeywordOnly { name, .. } => {
                    let by_keyword = by_name(name) == Some(target);
                    (by_keyword, by_keyword)
                }
                ParameterKind::Variadic { .. } => {
                    if parameter.is_variadic() {
                        counterpart = Some(*candidate);
                    } else if parameter.is_positional() && target >= position {
                        return Counterpart::Mixed;
                    }
                    continue;
                }
                ParameterKind::KeywordVariadic { .. } => {
                    if parameter.is_keyword_variadic() {
                        counterpart = Some(*candidate);
                    } else if parameter.keyword_name().is_some_and(|name| {
                        !others.iter().any(|named| named.callable_by_name(name))
                    }) {
                        return Counterpart::Mixed;
                    }
                    continue;
                }
            };
            if !any {
                continue;
            }
            // a `*args` or `**kwargs` here corresponds only to `other`'s own, so what else lands
            // in it is extra
            if !all
                || parameter.is_variadic()
                || parameter.is_keyword_variadic()
                || counterpart.replace(*candidate).is_some()
            {
                return Counterpart::Mixed;
            }
        }
        counterpart.map_or(Counterpart::Nothing, Counterpart::One)
    }

    /// Return positional parameter at given index, or `None` if `index` is out of range.
    ///
    /// Does not return variadic parameter.
    pub(crate) fn get_positional(&self, index: usize) -> Option<&Parameter<'db>> {
        self.get(index)
            .and_then(|parameter| parameter.is_positional().then_some(parameter))
    }

    /// Returns the explicit annotation on a positional `self` or `cls` parameter, excluding `*args`.
    pub(super) fn explicit_positional_receiver_annotation(&self) -> Option<Type<'db>> {
        self.get_positional(0)
            .filter(|parameter| !parameter.inferred_annotation)
            .map(Parameter::annotated_type)
    }

    /// Return a positional-only parameter (with index) with the given name.
    pub(crate) fn positional_only_by_name(&self, name: &str) -> Option<(usize, &Parameter<'db>)> {
        self.iter().enumerate().find(|(_, parameter)| {
            parameter.is_positional_only()
                && parameter
                    .name()
                    .map(|p_name| p_name == name)
                    .unwrap_or(false)
        })
    }

    /// Return the variadic parameter (`*args`), if any, and its index, or `None`.
    pub(crate) fn variadic(&self) -> Option<(usize, &Parameter<'db>)> {
        self.iter()
            .enumerate()
            .find(|(_, parameter)| parameter.is_variadic())
    }

    /// Return parameter (with index) for given name, or `None` if no such parameter.
    ///
    /// Does not return keywords (`**kwargs`) parameter.
    ///
    /// In an invalid signature, there could be multiple parameters with the same name; we will
    /// just return the first that matches.
    pub(crate) fn keyword_by_name(&self, name: &str) -> Option<(usize, &Parameter<'db>)> {
        self.iter()
            .enumerate()
            .find(|(_, parameter)| parameter.callable_by_name(name))
    }

    /// Return the keywords parameter (`**kwargs`), if any, and its index, or `None`.
    pub(crate) fn keyword_variadic(&self) -> Option<(usize, &Parameter<'db>)> {
        self.iter()
            .enumerate()
            .rfind(|(_, parameter)| parameter.is_keyword_variadic())
    }

    /// Moves required suffix elements that match a homogeneous variadic into its prefix.
    fn with_homogeneous_variadic_suffix_in_prefix(self, db: &'db dyn Db) -> Self {
        let Some((variadic_index, variadic)) = self.variadic() else {
            return self;
        };

        let matching_suffix_len = self.as_slice()[variadic_index + 1..]
            .iter()
            .take_while(|parameter| {
                parameter.is_positional_only()
                    && parameter.annotated_type().resolve_type_alias(db)
                        == variadic.annotated_type().resolve_type_alias(db)
            })
            .count();

        if matching_suffix_len == 0
            || self
                .as_slice()
                .get(variadic_index + matching_suffix_len + 1)
                .is_some_and(Parameter::is_positional)
        {
            return self;
        }

        let mut parameters = self.as_slice().to_vec();
        parameters[variadic_index..=variadic_index + matching_suffix_len].rotate_left(1);
        self.with_transformed_parameters(parameters)
    }

    /// basedpython: spells `**kwargs: **Kwargs`, which unpacks a keyword-variadic pack that is
    /// still unsolved, the way the callable arrow `(**Kwargs)` does, so that the two compare as
    /// the same parameter list. a positional prefix becomes the arrow's `(T1, …, **Kwargs)`
    ///
    /// ```by
    /// class A[**Kwargs]:
    ///     def get(self) -> (**Kwargs) -> int:
    ///         def f(**kwargs: **Kwargs) -> int: ...
    ///         return f
    /// ```
    ///
    /// only a pack the comparison treats as fixed is spelled this way. one it is solving is left
    /// as written, so that it is solved from the other side's keyword parameters, as call
    /// binding solves it from a call's keyword arguments
    ///
    /// a source's `*args: T` before the pack has no arrow spelling. against a target that is the
    /// same pack after `n` positional parameters, it takes the target's positional arguments past
    /// its own positional parameters, so it is spelled as that many positional-only `T`s
    fn with_keyword_pack_as_paramspec(
        &self,
        db: &'db dyn Db,
        inferable: TypeVarSet<'db>,
        target: Option<&Self>,
    ) -> Self {
        let Some((keyword_variadic, prefix)) = self.as_slice().split_last() else {
            return self.clone();
        };
        let Some(pack) = keyword_variadic.unpacked_keyword_pack(db) else {
            return self.clone();
        };
        if !self.is_standard() || pack.is_inferable(db, inferable) {
            return self.clone();
        }
        let mut prefix = prefix.to_vec();
        if let Some(variadic) = prefix.pop_if(|parameter| parameter.is_variadic()) {
            let Some((target_prefix, target_pack)) =
                target.and_then(Self::as_paramspec_with_prefix)
            else {
                return self.clone();
            };
            if variadic.has_starred_annotation() || !target_pack.is_same_typevar_as(db, pack) {
                return self.clone();
            }
            let absorbed = target_prefix.len().saturating_sub(prefix.len());
            prefix.extend(std::iter::repeat_n(
                Parameter::positional_only(None).with_annotated_type(variadic.annotated_type()),
                absorbed,
            ));
        }
        if !prefix.iter().all(Parameter::is_positional) {
            return self.clone();
        }
        if prefix.is_empty() {
            Self::paramspec(db, pack)
        } else {
            Self::concatenate(db, prefix, ConcatenateTail::ParamSpec(pack))
        }
    }

    /// basedpython: these parameters with one gradual half, `*args: *dynamic` or
    /// `**kwargs: **dynamic`, written out as the parameters it stands for in `source`, or `None`
    /// where neither is one.
    ///
    /// The half leaves its parameters unknown, so a source with any parameters there is one that
    /// it may stand for. Both halves together make the list gradual, which this leaves alone.
    fn fill_gradual_halves(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        source: &Self,
    ) -> Option<Self> {
        // a pack that a call has yet to solve is not one whose parameters are left unknown
        let is_half = |parameter: &Parameter<'db>| {
            parameter.has_starred_annotation()
                && parameter.is_gradual_half(db, env)
                && !parameter
                    .annotated_type()
                    .has_unspecialized_type_var(db, env)
        };
        if !self.is_standard() || !self.iter().any(is_half) {
            return None;
        }
        let source = source.expand_starred_variadic_annotations(db);
        let fills_positional = self
            .iter()
            .any(|parameter| parameter.is_variadic() && is_half(parameter));
        let given = self.positional().count();
        let mut filled = Vec::with_capacity(self.len() + source.len());
        for parameter in self {
            if !is_half(parameter) {
                filled.push(parameter.clone());
            } else if parameter.is_variadic() {
                filled.extend(
                    source
                        .positional()
                        .skip(given)
                        .map(|_| Parameter::positional_only(None).with_annotated_type(Type::any())),
                );
                if source.variadic().is_some() {
                    filled.push(
                        Parameter::variadic(Name::new_static("args"))
                            .with_annotated_type(Type::any()),
                    );
                }
            } else {
                let taken = if fills_positional { usize::MAX } else { given };
                filled.extend(
                    source
                        .iter()
                        .enumerate()
                        .filter(|(index, parameter)| {
                            parameter.is_keyword_only()
                                || *index >= taken && !parameter.is_variadic()
                        })
                        .filter_map(|(_, parameter)| parameter.keyword_name())
                        .filter(|name| self.keyword_by_name(name.as_str()).is_none())
                        .map(|name| {
                            Parameter::keyword_only(name.clone()).with_annotated_type(Type::any())
                        }),
                );
                if source.keyword_variadic().is_some() {
                    filled.push(
                        Parameter::keyword_variadic(Name::new_static("kwargs"))
                            .with_annotated_type(Type::any()),
                    );
                }
            }
        }
        Some(Self::standard(filled))
    }

    /// Expands an unpacked `*args` annotation into its logical callable parameters.
    ///
    /// Preserve the original `*args` definition and source position on every expanded parameter
    /// so diagnostics can identify its declaration after specialization or overload filtering.
    ///
    /// TODO: This also expands unsolved packs, producing positional suffixes that call binding
    /// does not support. Type mappings should preserve starred annotations and leave expansion
    /// to consumers that support the expanded representation, such as signature comparison.
    ///
    /// ```python
    /// from typing import Unpack
    ///
    /// def callback(*args: Unpack[tuple[int, str]]) -> None: ...
    /// ```
    fn expand_starred_variadic_annotations(&self, db: &'db dyn Db) -> Self {
        if !self.data.value.iter().any(|parameter| {
            (parameter.is_variadic() || parameter.is_keyword_variadic())
                && (parameter.has_starred_annotation()
                    || parameter.unpacked_typed_dict(db).is_some())
        }) {
            return self.clone();
        }

        let mut expanded = false;
        let mut parameters = Vec::with_capacity(self.data.value.len());
        for parameter in &self.data.value {
            // `**kwargs: Unpack[T]` with `T` bounded by `TypedDict` keeps the parameter in place
            // until `T` is solved; once it is, the solved `TypedDict` contributes its keys as
            // keyword-only parameters, exactly as a written-out `Unpack[SomeTypedDict]` would
            if let Some(unpacked_typed_dict) = parameter.unpacked_typed_dict(db) {
                expanded = true;
                Self::push_unpacked_typed_dict(db, &mut parameters, parameter, unpacked_typed_dict);
                continue;
            }
            // basedpython: `**kwargs: *Kwargs` contributes the pack's fields as keyword-only
            // parameters once the pack is specialized. while it is still unsolved the parameter
            // stays put, so call binding can infer the pack from the keyword arguments
            if parameter.is_keyword_variadic()
                && parameter.has_starred_annotation()
                && let Some(pack) = parameter.annotated_type().keyword_pack(db)
            {
                expanded = true;
                parameters.extend(pack.fields.into_iter().map(|(name, field_type)| {
                    Parameter::keyword_only(name.clone()).with_annotated_type(field_type)
                }));
                parameters.extend(pack.rest.cloned());
            } else if parameter.is_variadic()
                && parameter.has_starred_annotation()
                && let Some(tuple) = parameter.annotated_type().exact_tuple_instance_spec(db)
            {
                expanded = true;
                let positional_parameter = |ty| {
                    Parameter::positional_only(None)
                        .with_annotated_type(ty)
                        .with_definition(parameter.definition())
                        .with_source_parameter_index(parameter.source_parameter_index())
                };
                match tuple.as_ref() {
                    Tuple::Fixed(tuple) => {
                        parameters.extend(tuple.iter_all_elements().map(positional_parameter));
                    }
                    Tuple::Variable(variable) => {
                        let name = parameter
                            .name()
                            .cloned()
                            .unwrap_or_else(|| Name::new_static("args"));
                        let variadic = Parameter::variadic(name);
                        let variadic = match variable.variable() {
                            // Materializing `*Ts` can introduce a bottom tuple after the signature
                            // was created. Even a call supplying every fixed argument is unsafe.
                            VariableSegment::Bottom => return Self::top(),
                            VariableSegment::Homogeneous(element)
                            | VariableSegment::Exact(element) => {
                                variadic.with_annotated_type(element)
                            }
                            VariableSegment::TypeVarTuple(typevartuple) => variadic
                                .with_annotated_type(Type::TypeVar(typevartuple))
                                .with_starred_annotation(),
                            // basedpython: a parameter list has no way to say that its
                            // variadic parameter takes whole repetitions of several types, or one
                            // run and then another, so `*args: *((int, str) * int)` and
                            // `*args: *(*: int, *: str)` stay a single parameter, which call
                            // binding matches against the tuple as a whole.
                            VariableSegment::Repeated(_) | VariableSegment::Several(_) => {
                                parameters.push(parameter.clone());
                                continue;
                            }
                        };
                        parameters
                            .extend(variable.iter_prefix_elements().map(positional_parameter));
                        parameters.push(
                            variadic
                                .with_definition(parameter.definition())
                                .with_source_parameter_index(parameter.source_parameter_index()),
                        );
                        parameters
                            .extend(variable.iter_suffix_elements().map(positional_parameter));
                    }
                }
            } else {
                parameters.push(parameter.clone());
            }
        }

        if expanded {
            self.with_transformed_parameters(parameters)
        } else {
            self.clone()
        }
    }

    /// Expands adjacent `P.args`/`P.kwargs` placeholders into their mapped parameters.
    fn expand_paramspec_variadics(&self, db: &'db dyn Db) -> Self {
        let mut variadic_index = None;
        let mut paramspec_callable = None;

        for (index, parameter) in self.iter().enumerate() {
            if !parameter.is_variadic() {
                continue;
            }

            let Some(ParamSpecValue::Callable(callable)) =
                parameter.annotated_type().as_paramspec_value(db)
            else {
                continue;
            };

            variadic_index = Some(index);
            paramspec_callable = Some(callable);
            break;
        }

        let Some(variadic_index) = variadic_index else {
            return self.clone();
        };
        let Some(paramspec_callable) = paramspec_callable else {
            return self.clone();
        };

        let Some(keyword_variadic) = self.get(variadic_index + 1) else {
            return self.clone();
        };
        if !keyword_variadic.is_keyword_variadic() {
            return self.clone();
        }

        if keyword_variadic.annotated_type().as_paramspec_value(db)
            != Some(ParamSpecValue::Callable(paramspec_callable))
        {
            return self.clone();
        }

        let [mapped_signature] = paramspec_callable.signatures(db).overloads.as_slice() else {
            return self.clone();
        };

        let expanded = mapped_signature
            .parameters()
            .with_prefix(self.data.value[..variadic_index].iter().cloned());
        if variadic_index + 2 == self.len() {
            expanded
        } else {
            let parameters = expanded
                .iter()
                .cloned()
                .chain(self.data.value[variadic_index + 2..].iter().cloned());
            expanded.with_transformed_parameters(parameters)
        }
    }
}

impl<'db, 'a> IntoIterator for &'a Parameters<'db> {
    type Item = &'a Parameter<'db>;
    type IntoIter = std::slice::Iter<'a, Parameter<'db>>;

    fn into_iter(self) -> Self::IntoIter {
        self.data.value.iter()
    }
}

impl<'db> std::ops::Index<usize> for Parameters<'db> {
    type Output = Parameter<'db>;

    fn index(&self, index: usize) -> &Self::Output {
        &self.data.value[index]
    }
}

#[derive(Clone, Debug, PartialEq, Eq, get_size2::GetSize)]
pub(crate) struct ParameterDisplayName<N> {
    name: N,
    prefix: ParameterNamePrefix,
}

impl ParameterDisplayName<&Name> {
    pub(crate) fn into_owned(self) -> ParameterDisplayName<Name> {
        ParameterDisplayName {
            name: (*self.name).clone(),
            prefix: self.prefix,
        }
    }
}

impl<N: AsRef<str>> fmt::Display for ParameterDisplayName<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.prefix.as_str())?;
        f.write_str(self.name.as_ref())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, get_size2::GetSize)]
enum ParameterNamePrefix {
    None,
    Variadic,
    KeywordVariadic,
}

impl ParameterNamePrefix {
    const fn as_str(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Variadic => "*",
            Self::KeywordVariadic => "**",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) struct Parameter<'db> {
    /// Annotated type of the parameter. If no annotation was provided, this is `Unknown`.
    annotated_type: Type<'db>,

    /// The source definition represented by this parameter, if any.
    ///
    /// For source-backed signatures, this is the definition of the parameter itself. For
    /// synthesized signatures, this can point to the field or declaration that the synthesized
    /// parameter represents, such as a dataclass field or `TypedDict` item. IDE features use this to
    /// navigate from keyword arguments back to the declaration that defines the accepted keyword.
    definition: Option<Definition<'db>>,

    /// Does the type of this parameter come from an explicit annotation, or was it inferred from
    /// the context, like `Unknown` for any normal un-annotated parameter, `Self` for the `self`
    /// parameter of instance method, or `type[Self]` for `cls` parameter of classmethods.
    inferred_annotation: bool,

    /// Syntax-level annotation kind for cases where the annotation has special parameter semantics.
    annotation_kind: ParameterAnnotationKind,

    /// basedpython: the parameter was declared with the `context` prefix, so an
    /// unmatched argument for it is resolved implicitly from `context`
    /// declarations in scope at the call site
    is_context: bool,

    /// basedpython: whether the parameter is the implicit receiver of a
    /// `T.() -> R` callable, or one of a list's repeated `_`s
    role: ParameterRole,

    /// basedpython: the `local` / `once` modifier the parameter was declared
    /// with — the `local` of `(local int) -> None` or of `def f(local x: int)`
    ///
    /// it constrains the *implementation* of a callable of this type, not its
    /// callers: the value bound here does not outlive the call, so the callback
    /// body may not let it escape. two callables that differ only here have the
    /// same call interface and stay mutually assignable — nothing in the
    /// relation machinery reads this. a `ParamSpec` doesn't carry it
    borrow: ParameterBorrow,

    /// Position of the source parameter that owns this logical parameter.
    ///
    /// Expanded tuple and `TypedDict` parameters retain the position of their original `*args` or
    /// `**kwargs` declaration. Store positions one-based so `None` does not increase the size of
    /// this struct.
    source_parameter_index: Option<NonZeroU32>,

    kind: ParameterKind<'db>,
}

/// basedpython: what a parameter is, beyond its kind, that a signature shows or a
/// diagnostic says about it
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, get_size2::GetSize)]
enum ParameterRole {
    Plain,
    /// the implicit receiver of a `T.() -> R` callable — it is bound by an `x.fn()` call and
    /// supplies the implicit member scope of a trailing lambda block
    Receiver,
    /// one of a parameter list's repeated `_`s. every one after the first has a name the
    /// lowering gave it, which the author never wrote
    RepeatedUnderscore,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, get_size2::GetSize)]
enum ParameterAnnotationKind {
    Normal,

    /// Variadic parameters can have starred annotations, e.g.
    /// - `*args: *Ts`
    /// - `*args: *tuple[int, ...]`
    /// - `*args: *tuple[int, *tuple[str, ...], bytes]`
    ///
    /// The `*` prior to the type gives the annotation a different meaning,
    /// so this must be propagated upwards.
    Starred,

    /// The parameter was declared as `**kwargs: Unpack[TypedDict]`.
    UnpackedTypedDictKwargs,

    /// basedpython: the parameter unpacks a protocol's data members into keyword-only
    /// parameters, spelled `(**P) -> R` in a callable arrow.
    UnpackedProtocolKwargs,
}

impl<'db> Parameter<'db> {
    pub(crate) fn positional_only(name: Option<Name>) -> Self {
        Self {
            annotated_type: Type::unknown(),
            definition: None,
            inferred_annotation: true,
            annotation_kind: ParameterAnnotationKind::Normal,
            is_context: false,
            role: ParameterRole::Plain,
            borrow: ParameterBorrow::None,
            source_parameter_index: None,
            kind: ParameterKind::PositionalOnly {
                name,
                default_type: None,
            },
        }
    }

    pub(crate) fn positional_or_keyword(name: Name) -> Self {
        Self {
            annotated_type: Type::unknown(),
            definition: None,
            inferred_annotation: true,
            annotation_kind: ParameterAnnotationKind::Normal,
            is_context: false,
            role: ParameterRole::Plain,
            borrow: ParameterBorrow::None,
            source_parameter_index: None,
            kind: ParameterKind::PositionalOrKeyword {
                name,
                default_type: None,
            },
        }
    }

    pub(crate) fn variadic(name: Name) -> Self {
        Self {
            annotated_type: Type::unknown(),
            definition: None,
            inferred_annotation: true,
            annotation_kind: ParameterAnnotationKind::Normal,
            is_context: false,
            role: ParameterRole::Plain,
            borrow: ParameterBorrow::None,
            source_parameter_index: None,
            kind: ParameterKind::Variadic { name },
        }
    }

    pub(crate) fn keyword_only(name: Name) -> Self {
        Self {
            annotated_type: Type::unknown(),
            definition: None,
            inferred_annotation: true,
            annotation_kind: ParameterAnnotationKind::Normal,
            is_context: false,
            role: ParameterRole::Plain,
            borrow: ParameterBorrow::None,
            source_parameter_index: None,
            kind: ParameterKind::KeywordOnly {
                name,
                default_type: None,
            },
        }
    }

    pub(crate) fn keyword_variadic(name: Name) -> Self {
        Self {
            annotated_type: Type::unknown(),
            definition: None,
            inferred_annotation: true,
            annotation_kind: ParameterAnnotationKind::Normal,
            is_context: false,
            role: ParameterRole::Plain,
            borrow: ParameterBorrow::None,
            source_parameter_index: None,
            kind: ParameterKind::KeywordVariadic { name },
        }
    }

    /// Set the annotated type for this parameter. This also marks the annotation as explicit
    /// (not inferred), so it will be displayed.
    pub(crate) fn with_annotated_type(mut self, annotated_type: Type<'db>) -> Self {
        self.annotated_type = annotated_type;
        self.inferred_annotation = false;
        self
    }

    /// Set the inferred type without displaying it as an explicit annotation.
    pub(super) fn with_inferred_type(mut self, inferred_type: Type<'db>) -> Self {
        self.annotated_type = inferred_type;
        self.inferred_annotation = true;
        self
    }

    pub(crate) fn with_starred_annotation(mut self) -> Self {
        self.annotation_kind = ParameterAnnotationKind::Starred;
        self
    }

    /// basedpython: mark a keyword-variadic parameter as unpacking its annotation's keys
    /// into keyword-only parameters. [`Parameters::from_annotation`] performs the expansion,
    /// the same way it does for a `def`'s `**kwargs: Unpack[TypedDict]`
    pub(crate) fn with_unpacked_kwargs(
        mut self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Self {
        match self.annotated_type.unpacked_kwargs(db, env) {
            Some(UnpackedKwargs::TypedDict) => {
                self.annotation_kind = ParameterAnnotationKind::UnpackedTypedDictKwargs;
            }
            Some(UnpackedKwargs::Protocol(_)) => {
                self.annotation_kind = ParameterAnnotationKind::UnpackedProtocolKwargs;
            }
            Some(UnpackedKwargs::ParameterPack) | None => {
                if self.annotated_type == Type::any() {
                    self.annotation_kind = ParameterAnnotationKind::Starred;
                }
            }
        }
        self
    }

    /// basedpython: whether this variadic parameter leaves the parameters it stands for unknown,
    /// in a module that reads only what is written as gradual as gradual: `*args: *dynamic`,
    /// `**kwargs: **dynamic`, and one with no annotation. `*args: dynamic` takes any number of
    /// unchecked arguments, which is a parameter like any other
    fn is_gradual_half(&self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> bool {
        match self.annotated_type {
            // an annotation that failed to resolve is an error reported where it is written
            Type::Dynamic(DynamicType::Any) => {
                self.inferred_annotation || self.has_starred_annotation()
            }
            Type::Dynamic(_) => true,
            annotated => {
                self.is_variadic()
                    && self.has_starred_annotation()
                    && annotated
                        .exact_tuple_instance_spec(db)
                        .is_some_and(|tuple| tuple.is_gradual_run(db, env))
            }
        }
    }

    /// basedpython: write a [gradual half](Self::is_gradual_half) of a gradual pair as the pair in
    /// `...` has it, with the type each argument is checked against
    fn make_gradual_half_plain(&mut self, db: &'db dyn Db) {
        if !(self.is_variadic() || self.is_keyword_variadic()) {
            return;
        }
        if let Some(element) = self
            .annotated_type
            .exact_tuple_instance_spec(db)
            .and_then(|tuple| tuple.variable_element_type(db))
        {
            self.annotated_type = element;
        }
        self.annotation_kind = ParameterAnnotationKind::Normal;
    }

    /// basedpython: the protocol whose data members this parameter unpacks into keyword-only
    /// parameters, for a `(**P) -> R` callable arrow.
    fn unpacked_protocol(&self, db: &'db dyn Db) -> Option<ProtocolInstanceType<'db>> {
        (self.is_keyword_variadic()
            && matches!(
                self.annotation_kind,
                ParameterAnnotationKind::UnpackedProtocolKwargs
            ))
        .then(|| {
            self.annotated_type
                .resolve_type_alias(db)
                .as_protocol_instance()
        })
        .flatten()
    }

    /// basedpython: this parameter made keyword-only, keeping its name, annotation and default.
    ///
    /// `None` for a parameter no keyword can name: a variadic one, or a positional-only one that
    /// a `Callable` annotation left unnamed.
    fn into_keyword_only(self) -> Option<Self> {
        let (name, default_type) = match self.kind {
            ParameterKind::PositionalOnly {
                name: Some(name),
                default_type,
            }
            | ParameterKind::PositionalOrKeyword { name, default_type }
            | ParameterKind::KeywordOnly { name, default_type } => (name, default_type),
            ParameterKind::PositionalOnly { name: None, .. }
            | ParameterKind::Variadic { .. }
            | ParameterKind::KeywordVariadic { .. } => return None,
        };
        Some(Self {
            kind: ParameterKind::KeywordOnly { name, default_type },
            ..self
        })
    }

    /// basedpython: this parameter made positional-only, keeping its name, annotation and default.
    ///
    /// `None` for a variadic parameter, which stands for a run of arguments rather than one.
    fn into_positional_only(self) -> Option<Self> {
        let (name, default_type) = match self.kind {
            ParameterKind::PositionalOnly { name, default_type } => (name, default_type),
            ParameterKind::PositionalOrKeyword { name, default_type }
            | ParameterKind::KeywordOnly { name, default_type } => (Some(name), default_type),
            ParameterKind::Variadic { .. } | ParameterKind::KeywordVariadic { .. } => return None,
        };
        Some(Self {
            kind: ParameterKind::PositionalOnly { name, default_type },
            ..self
        })
    }

    pub(crate) fn with_default_type(mut self, default: Type<'db>) -> Self {
        self.set_default_type(ParameterDefault::Inferred(default));
        self
    }

    /// Give this parameter a default in place.
    ///
    /// A variadic parameter stands for a run of arguments rather than one, so there is nothing
    /// for a caller to leave out and nothing a default would mean.
    fn set_default_type(&mut self, default: ParameterDefault<'db>) {
        match &mut self.kind {
            ParameterKind::PositionalOnly { default_type, .. }
            | ParameterKind::PositionalOrKeyword { default_type, .. }
            | ParameterKind::KeywordOnly { default_type, .. } => {
                *default_type = Some(default);
            }
            ParameterKind::Variadic { .. } | ParameterKind::KeywordVariadic { .. } => {
                panic!("cannot set default value for variadic parameter")
            }
        }
    }

    pub(crate) fn with_optional_default_type(self, default: Option<Type<'db>>) -> Self {
        if let Some(default) = default {
            self.with_default_type(default)
        } else {
            self
        }
    }

    /// Set the source definition represented by this parameter.
    pub(crate) fn with_definition(mut self, definition: Option<Definition<'db>>) -> Self {
        self.definition = definition;
        self
    }

    /// Records the source position without replacing a synthesized parameter's IDE definition.
    ///
    /// A `TypedDict` field can then keep its declaration for navigation while diagnostics refer
    /// to the enclosing `**kwargs` parameter.
    fn with_source_parameter_index(mut self, index: Option<usize>) -> Self {
        self.source_parameter_index = index
            .and_then(|index| u32::try_from(index).ok())
            .and_then(|index| index.checked_add(1))
            .and_then(NonZeroU32::new);
        self
    }

    /// Returns the original source parameter's position before variadic expansion.
    pub(crate) fn source_parameter_index(&self) -> Option<usize> {
        self.source_parameter_index
            .map(|index| index.get() as usize - 1)
    }

    fn apply_type_mapping_impl<'a>(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        type_mapping: &TypeMapping<'a, 'db>,
        tcx: TypeContext<'db>,
        visitor: &ApplyTypeMappingVisitor<'_, 'db>,
    ) -> Self {
        Self {
            annotated_type: self.annotated_type.apply_type_mapping_impl(
                db,
                env,
                type_mapping,
                tcx,
                visitor,
            ),
            definition: self.definition,
            kind: self
                .kind
                .apply_type_mapping_impl(db, env, type_mapping, tcx, visitor),
            inferred_annotation: self.inferred_annotation,
            annotation_kind: self.annotation_kind,
            is_context: self.is_context,
            role: self.role,
            borrow: self.borrow,
            source_parameter_index: self.source_parameter_index,
        }
    }

    fn cycle_normalized(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        previous: &Self,
        cycle: &salsa::Cycle,
    ) -> Self {
        let annotated_type =
            self.annotated_type
                .cycle_normalized(db, env, previous.annotated_type, cycle);

        let kind = self.kind.cycle_normalized(db, env, &previous.kind, cycle);

        Self {
            annotated_type,
            definition: self.definition,
            inferred_annotation: self.inferred_annotation,
            annotation_kind: self.annotation_kind,
            is_context: self.is_context,
            role: self.role,
            borrow: self.borrow,
            source_parameter_index: self.source_parameter_index,
            kind,
        }
    }

    fn recursive_type_normalized_impl(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        div: Type<'db>,
        nested: bool,
    ) -> Option<Self> {
        let Parameter {
            annotated_type,
            definition,
            annotation_kind,
            inferred_annotation,
            is_context,
            role,
            borrow,
            source_parameter_index,
            kind,
        } = self;

        let normalize_type = |ty: Type<'db>| {
            let normalized = ty.recursive_type_normalized_impl(db, env, div, true);
            if nested {
                normalized
            } else {
                Some(normalized.unwrap_or(div))
            }
        };
        let annotated_type = normalize_type(*annotated_type)?;

        let mut kind = kind.clone();
        match &mut kind {
            ParameterKind::PositionalOnly { default_type, .. }
            | ParameterKind::PositionalOrKeyword { default_type, .. }
            | ParameterKind::KeywordOnly { default_type, .. } => {
                if let Some(ParameterDefault::Inferred(ty) | ParameterDefault::Initialising(ty)) =
                    default_type
                {
                    *ty = normalize_type(*ty)?;
                }
            }
            ParameterKind::Variadic { .. } | ParameterKind::KeywordVariadic { .. } => {}
        }

        Some(Self {
            annotated_type,
            definition: *definition,
            inferred_annotation: *inferred_annotation,
            annotation_kind: *annotation_kind,
            is_context: *is_context,
            role: *role,
            borrow: *borrow,
            source_parameter_index: *source_parameter_index,
            kind,
        })
    }

    fn from_node_and_kind(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        index: &SemanticIndex<'db>,
        infer_annotation: &impl Fn(&ast::Expr) -> (Type<'db>, TypeExpressionFlags),
        parameter: &ast::Parameter,
        kind: ParameterKind<'db>,
    ) -> Self {
        let definition = Some(index.expect_single_definition(db, parameter));

        let (annotated_type, inferred_annotation, annotation_flags, has_starred_annotation) =
            if let Some(annotation) = parameter.annotation() {
                let (ty, flags) = infer_annotation(annotation);
                (ty, false, flags, annotation.is_starred_expr())
            } else {
                (Type::unknown(), true, TypeExpressionFlags::empty(), false)
            };
        let has_unpacked_variadic_annotation = matches!(&kind, ParameterKind::Variadic { .. })
            && annotation_flags.contains(TypeExpressionFlags::UNPACK);
        let is_unpacked_typed_dict_kwargs = matches!(&kind, ParameterKind::KeywordVariadic { .. })
            && (unpacked_typed_dict_from_kwargs_annotation(db, annotated_type, annotation_flags)
                .is_some()
                // `**kwargs: Unpack[T]` where `T` is bounded by `TypedDict` is an unpacked
                // `TypedDict` too; which keys it contributes is only known once `T` is solved
                || (annotation_flags.contains(TypeExpressionFlags::UNPACK)
                    && annotated_type.is_typed_dict_bounded_typevar(db, env)));
        let annotation_kind = if is_unpacked_typed_dict_kwargs {
            ParameterAnnotationKind::UnpackedTypedDictKwargs
        } else if has_starred_annotation
            || has_unpacked_variadic_annotation
            // basedpython: `**kwargs: Unpack[Any]`, the python spelling of `**dynamic`
            || (annotated_type == Type::any()
                && annotation_flags.contains(TypeExpressionFlags::UNPACK))
        {
            ParameterAnnotationKind::Starred
        } else {
            ParameterAnnotationKind::Normal
        };
        Self {
            annotated_type,
            definition,
            inferred_annotation,
            annotation_kind,
            is_context: parameter.is_context,
            role: ParameterRole::Plain,
            borrow: parameter.borrow,
            source_parameter_index: None,
            kind,
        }
    }

    /// basedpython: this parameter under `name`, the one the lowering writes it with, and
    /// positional-only when the lowering puts it before a `/`. `underscore` says it is one of
    /// the list's repeated `_`s
    pub(crate) fn lowered_as(
        mut self,
        name: Name,
        positional_only: bool,
        underscore: bool,
    ) -> Self {
        if underscore {
            self.role = ParameterRole::RepeatedUnderscore;
        }
        self.kind = match self.kind {
            ParameterKind::PositionalOnly {
                name: written,
                default_type,
            } => ParameterKind::PositionalOnly {
                name: written.map(|_| name),
                default_type,
            },
            ParameterKind::PositionalOrKeyword { default_type, .. } if positional_only => {
                ParameterKind::PositionalOnly {
                    name: Some(name),
                    default_type,
                }
            }
            ParameterKind::PositionalOrKeyword { default_type, .. } => {
                ParameterKind::PositionalOrKeyword { name, default_type }
            }
            ParameterKind::Variadic { .. } => ParameterKind::Variadic { name },
            ParameterKind::KeywordOnly { default_type, .. } => {
                ParameterKind::KeywordOnly { name, default_type }
            }
            ParameterKind::KeywordVariadic { .. } => ParameterKind::KeywordVariadic { name },
        };
        self
    }

    /// basedpython: whether this parameter is one of a list's repeated `_`s. every one after
    /// the first has a name the lowering gave it, which the author never wrote
    pub(crate) fn is_repeated_underscore(&self) -> bool {
        self.role == ParameterRole::RepeatedUnderscore
    }

    /// Returns `true` if this is a keyword-only parameter.
    pub(crate) fn is_keyword_only(&self) -> bool {
        matches!(self.kind, ParameterKind::KeywordOnly { .. })
    }

    /// Returns `true` if this is a positional-only parameter.
    pub(crate) fn is_positional_only(&self) -> bool {
        matches!(self.kind, ParameterKind::PositionalOnly { .. })
    }

    /// Returns `true` if this is a variadic parameter.
    pub(crate) fn is_variadic(&self) -> bool {
        matches!(self.kind, ParameterKind::Variadic { .. })
    }

    /// Returns `true` if this is a keyword-variadic parameter.
    pub(crate) fn is_keyword_variadic(&self) -> bool {
        matches!(self.kind, ParameterKind::KeywordVariadic { .. })
    }

    /// basedpython: the keyword-variadic pack this parameter unpacks, `J` in `**kwargs: **J`
    pub(crate) fn unpacked_keyword_pack(
        &self,
        db: &'db dyn Db,
    ) -> Option<BoundTypeVarInstance<'db>> {
        if !self.is_keyword_variadic() || !self.has_starred_annotation() {
            return None;
        }
        match self.annotated_type {
            Type::TypeVar(pack)
                if pack.is_keyword_variadic(db) && pack.paramspec_attr(db).is_none() =>
            {
                Some(pack)
            }
            _ => None,
        }
    }

    /// Returns `true` if this is either a positional-only or standard (positional or keyword)
    /// parameter.
    pub(crate) fn is_positional(&self) -> bool {
        matches!(
            self.kind,
            ParameterKind::PositionalOnly { .. } | ParameterKind::PositionalOrKeyword { .. }
        )
    }

    /// Returns the name of this parameter if it is a keyword-only or standard parameter.
    pub(crate) fn keyword_name(&self) -> Option<&Name> {
        match &self.kind {
            ParameterKind::PositionalOrKeyword { name, .. }
            | ParameterKind::KeywordOnly { name, .. } => Some(name),
            _ => None,
        }
    }

    fn callable_by_name(&self, name: &str) -> bool {
        match &self.kind {
            ParameterKind::PositionalOrKeyword {
                name: param_name, ..
            }
            | ParameterKind::KeywordOnly {
                name: param_name, ..
            } => param_name == name,
            _ => false,
        }
    }

    fn unpacked_typed_dict(&self, db: &'db dyn Db) -> Option<TypedDictType<'db>> {
        (self.is_keyword_variadic()
            && matches!(
                self.annotation_kind,
                ParameterAnnotationKind::UnpackedTypedDictKwargs
            ))
        .then(|| self.annotated_type.resolve_type_alias(db).as_typed_dict())
        .flatten()
    }

    /// Annotated type of the parameter. If no annotation was provided, this is `Unknown`.
    pub(crate) fn annotated_type(&self) -> Type<'db> {
        self.annotated_type
    }

    /// basedpython: whether this is a `context` parameter, implicitly fillable
    /// from `context` declarations in scope at the call site
    pub(crate) fn is_context(&self) -> bool {
        self.is_context
    }

    /// basedpython: whether this is the implicit receiver parameter of a
    /// `T.() -> R` callable
    pub(crate) fn is_receiver(&self) -> bool {
        self.role == ParameterRole::Receiver
    }

    /// basedpython: the `local` / `once` modifier this parameter was declared
    /// with
    pub(crate) fn borrow(&self) -> ParameterBorrow {
        self.borrow
    }

    /// basedpython: this parameter with the `local` / `once` modifier `borrow`
    fn with_borrow(mut self, borrow: ParameterBorrow) -> Self {
        self.borrow = borrow;
        self
    }

    /// basedpython: this parameter with the modifiers a callable type's parameter
    /// list wrote for it
    pub(crate) fn with_modifiers(mut self, modifiers: CallableParameterModifiers) -> Self {
        self.borrow = modifiers.borrow;
        self.is_context = modifiers.is_context;
        self
    }

    /// basedpython: mark this parameter as the implicit receiver of a
    /// `T.() -> R` callable
    pub(crate) fn with_receiver(mut self) -> Self {
        self.role = ParameterRole::Receiver;
        self
    }

    pub(super) fn argument_context_type(&self) -> Option<Type<'db>> {
        // The fallback `Unknown` for a missing annotation provides no context for an argument.
        if self.inferred_annotation && self.annotated_type == Type::unknown() {
            return None;
        }

        Some(self.annotated_type)
    }

    /// Returns the source definition represented by this parameter, if any.
    pub(crate) fn definition(&self) -> Option<Definition<'db>> {
        self.definition
    }

    /// basedpython: whether this parameter's annotation is the type of each argument it receives,
    /// which is not so of `*args: *Ts`, `*args: P.args` or `**kwargs: Unpack[TD]`, each of which
    /// says something about the whole run instead
    fn annotates_each_argument(&self, db: &'db dyn Db) -> bool {
        matches!(self.annotation_kind, ParameterAnnotationKind::Normal)
            && !matches!(self.annotated_type, Type::TypeVar(typevar) if typevar.is_paramspec(db))
    }

    /// Return `true` if this parameter has an unpacked variadic annotation,
    /// e.g. `*args: *Ts`, `*args: Unpack[Ts]`, or
    /// `*args: *tuple[int, *tuple[str, ...], bytes]`.
    pub(crate) fn has_starred_annotation(&self) -> bool {
        matches!(self.annotation_kind, ParameterAnnotationKind::Starred)
    }

    /// Kind of the parameter.
    pub(crate) fn kind(&self) -> &ParameterKind<'db> {
        &self.kind
    }

    /// Whether or not the type of this parameter should be displayed.
    pub(crate) fn should_annotation_be_displayed(&self) -> bool {
        !self.inferred_annotation
    }

    /// Whether the type of this parameter was inferred rather than written as an annotation.
    pub(crate) fn has_inferred_annotation(&self) -> bool {
        self.inferred_annotation
    }

    /// Name of the parameter (if it has one).
    pub(crate) fn name(&self) -> Option<&ast::name::Name> {
        match &self.kind {
            ParameterKind::PositionalOnly { name, .. } => name.as_ref(),
            ParameterKind::PositionalOrKeyword { name, .. } => Some(name),
            ParameterKind::Variadic { name } => Some(name),
            ParameterKind::KeywordOnly { name, .. } => Some(name),
            ParameterKind::KeywordVariadic { name } => Some(name),
        }
    }

    /// Display name of the parameter, if it has one.
    pub(crate) fn display_name(&self) -> Option<ParameterDisplayName<&Name>> {
        // basedpython: a repeated `_` is shown as the `_` the author wrote
        static UNDERSCORE: Name = Name::new_static("_");
        let prefix = match self.kind {
            ParameterKind::Variadic { .. } => ParameterNamePrefix::Variadic,
            ParameterKind::KeywordVariadic { .. } => ParameterNamePrefix::KeywordVariadic,
            _ => ParameterNamePrefix::None,
        };
        let name = if self.is_repeated_underscore() {
            Some(&UNDERSCORE)
        } else {
            self.name()
        };
        name.map(|name| ParameterDisplayName { name, prefix })
    }

    /// Returns whether this parameter has a default without inferring its type.
    pub(crate) fn has_default(&self) -> bool {
        self.default().is_some()
    }

    fn default(&self) -> Option<ParameterDefault<'db>> {
        match self.kind {
            ParameterKind::PositionalOnly { default_type, .. }
            | ParameterKind::PositionalOrKeyword { default_type, .. }
            | ParameterKind::KeywordOnly { default_type, .. } => default_type,
            ParameterKind::Variadic { .. } | ParameterKind::KeywordVariadic { .. } => None,
        }
    }

    /// Infer the default-value type only when its value is needed, such as for display or a
    /// dataclass field specifier. Callable compatibility only needs [`Self::has_default`].
    pub(crate) fn default_type(&self, db: &'db dyn Db) -> Option<Type<'db>> {
        self.default().map(|default| default.ty(db))
    }

    /// Returns a default type stored directly in the signature, without running inference.
    /// Deferred source defaults return `None`, even if their type is already cached. Use
    /// [`Self::default_type`] when the actual default type is needed.
    pub(crate) fn eager_default_type(&self) -> Option<Type<'db>> {
        self.default().and_then(ParameterDefault::eager_type)
    }

    /// basedpython: the type of this parameter's default when a call that leaves the argument out
    /// has to be specialized to accept it. see [`initialising_default_type`]
    pub(crate) fn initialising_default_type(&self, db: &'db dyn Db) -> Option<Type<'db>> {
        match self.default()? {
            ParameterDefault::Deferred(parameter) => initialising_default_type(db, parameter),
            ParameterDefault::Initialising(ty) => Some(ty),
            // a synthesized signature's default has no written parameter it was checked against
            ParameterDefault::Inferred(_) => None,
        }
    }

    /// basedpython: whether this parameter's default is a placeholder `...` rather than a value
    /// see [`is_placeholder_default`]
    fn is_placeholder_default(&self, db: &'db dyn Db) -> bool {
        matches!(
            self.default(),
            Some(ParameterDefault::Deferred(parameter)) if is_placeholder_default(db, parameter)
        )
    }

    /// Rewrites a positional-or-keyword parameter as keyword-only while preserving its metadata.
    fn positional_or_keyword_to_keyword_only(&self) -> Self {
        let mut result = self.clone();
        if let ParameterKind::PositionalOrKeyword { name, default_type } = &self.kind {
            result.kind = ParameterKind::KeywordOnly {
                name: name.clone(),
                default_type: *default_type,
            };
        }
        result
    }
}

/// A parameter default whose presence is known without evaluating its type.
///
/// Defaults on function definitions retain the parameter's stable definition identity. Synthesized
/// signatures, including partially applied callables, can instead supply an already inferred type.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub enum ParameterDefault<'db> {
    /// An already inferred default.
    Inferred(Type<'db>),
    /// basedpython: an already inferred default that initialises a type variable of the
    /// parameter's annotation — one an override inherits, where the override's annotation is not
    /// the one the default was written against. see `initialising_default_type`
    Initialising(Type<'db>),
    /// A source parameter whose default is inferred on demand.
    Deferred(Definition<'db>),
}

impl<'db> ParameterDefault<'db> {
    fn ty(self, db: &'db dyn Db) -> Type<'db> {
        match self {
            Self::Inferred(ty) | Self::Initialising(ty) => ty,
            Self::Deferred(parameter) => parameter_default_type(db, parameter),
        }
    }

    fn eager_type(self) -> Option<Type<'db>> {
        match self {
            Self::Inferred(ty) | Self::Initialising(ty) => Some(ty),
            Self::Deferred(_) => None,
        }
    }

    fn map_type(self, f: impl FnOnce(Type<'db>) -> Type<'db>) -> Self {
        match self {
            Self::Inferred(ty) => Self::Inferred(f(ty)),
            Self::Initialising(ty) => Self::Initialising(f(ty)),
            // A source default is a runtime value, not part of the callable's type parameters.
            // Specializing or otherwise transforming the signature must not evaluate it.
            Self::Deferred(_) => self,
        }
    }
}

#[salsa::tracked(
    returns(copy),
    cycle_initial=|_, id, _, _| Type::divergent(id),
    cycle_fn=|db, cycle, previous: &Type<'db>, ty: Type<'db>, parameter: Definition<'db>| {
        ty.cycle_normalized(db, &ProgramEnvironment::from_definition(parameter), *previous, cycle)
    },
    heap_size=ruff_memory_usage::heap_size
)]
fn parameter_default_type<'db>(db: &'db dyn Db, parameter: Definition<'db>) -> Type<'db> {
    let DefinitionKind::Parameter(ParameterDefinitionNodeKind::Parameter(node, _)) =
        parameter.kind(db)
    else {
        return Type::unknown();
    };
    let Some(function) = parameter.scope(db).node(db).as_function() else {
        return Type::unknown();
    };
    let program_file = parameter.program_file(db);
    let function = semantic_index(db, program_file).expect_single_definition(db, function);
    let module = parsed_module(db, program_file.python_file(db)).load(db);
    let Some(default) = node.node(&module).default() else {
        return Type::unknown();
    };
    // Use the function's default inference so the default retains its annotation context.
    // Nested callable defaults still need the existing cycle-breaking normalization.
    // basedpython: the default is one object every call is handed, which an earlier call
    // may have advanced
    let env = ProgramEnvironment::from_definition(function);
    infer_function_default_types(db, function)
        .expression_type(default)
        .replace_parameter_defaults(db, &env)
        .forget_generator_items(db, &env)
}

/// whether `parameter`'s default is the `...` a declaration writes in place of a value it does
/// not have: in a stub, on an `@overload` or `@abstractmethod`, on a protocol method, or under
/// `if TYPE_CHECKING:`
///
/// such a default is not checked against the annotation, and it says nothing about the value a
/// call that leaves the argument out receives
#[salsa::tracked(returns(copy), heap_size=ruff_memory_usage::heap_size)]
pub(crate) fn is_placeholder_default<'db>(db: &'db dyn Db, parameter: Definition<'db>) -> bool {
    let DefinitionKind::Parameter(ParameterDefinitionNodeKind::Parameter(node, _)) =
        parameter.kind(db)
    else {
        return false;
    };
    let scope = parameter.scope(db);
    let Some(function) = scope.node(db).as_function() else {
        return false;
    };
    let program_file = parameter.program_file(db);
    let module = parsed_module(db, program_file.python_file(db)).load(db);
    let Some(default) = node.node(&module).default() else {
        return false;
    };
    if !default.is_ellipsis_literal_expr() {
        return false;
    }
    if parameter.file(db).is_stub(db) {
        return true;
    }
    let index = semantic_index(db, program_file);
    let body_scope = scope.file_scope_id(db);
    index.is_in_type_checking_block(body_scope, default.range())
        || is_overload_or_abstractmethod(
            db,
            index.expect_single_definition(db, function),
            function.node(&module),
        )
        || index
            .class_definition_of_method(db, body_scope)
            .and_then(|class| original_class_type(db, class))
            .is_some_and(|class| class.is_protocol(db))
}

/// basedpython: how a parameter's default relates to the specializations of its annotation
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) enum DefaultFit<'db> {
    /// the default fits whatever the annotation's type variables are, or there is no default or
    /// annotation to relate
    Every,
    /// the `...` a declaration writes in place of a value. see [`is_placeholder_default`]
    Placeholder,
    /// the default fits some specializations of the annotation but not all of them, so a call
    /// that leaves the argument out has to pick one it fits. see [`default_initialises`]
    Initialises(Type<'db>),
    /// no specialization a call can pick fits the default
    Never,
}

/// basedpython: how a default of type `default` relates to the annotation `declared` of
/// `parameter`, which it belongs to either as written or, for an override, as inherited
pub(crate) fn relate_default<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    parameter: Definition<'db>,
    declared: Type<'db>,
    default: Type<'db>,
) -> DefaultFit<'db> {
    if default.is_assignable_to(db, env, declared) {
        DefaultFit::Every
    } else if default_initialises(db, env, parameter, declared, default) {
        DefaultFit::Initialises(default)
    } else {
        DefaultFit::Never
    }
}

/// basedpython: whether a default of type `default` initialises a type variable of the annotation
/// `declared` on `parameter`: it fits some specialization of the type variables that a call
/// solves or is given. [`relate_default`] asks this only of a default that does not fit every
/// one
///
/// `1` initialises `T` in `def f[T](t: T = 1)`, which `f()` solves to `Literal[1]`. the type
/// variables a call supplies are those of the function itself and, for a method, of its class —
/// a method's call is given its class's by the receiver, as in `A[int]().m()`. a type variable of
/// an enclosing function is fixed in the body the function is defined in, so no call can
/// specialize it to fit
///
/// a default's type is the type of the value made where the `def` runs, which every call shares,
/// so a type that names one of those type variables does not describe it: `[1]` against `list[T]`
/// is inferred as `list[T | int]`, but no call can make the list that is actually there hold its
/// `T`. such a default initialises nothing
fn default_initialises<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    parameter: Definition<'db>,
    declared: Type<'db>,
    default: Type<'db>,
) -> bool {
    let scope = parameter.scope(db);
    let index = semantic_index(db, parameter.program_file(db));
    let Some(function) = scope.node(db).as_function() else {
        return false;
    };
    let function = BindingContext::Definition(index.expect_single_definition(db, function));
    let class = index
        .class_definition_of_method(db, scope.file_scope_id(db))
        .map(BindingContext::Definition);
    let is_supplied = |typevar: BoundTypeVarInstance<'db>| {
        let context = typevar.binding_context(db);
        context == function || Some(context) == class
    };
    if names_free_typevar(db, env, default, &is_supplied) {
        return false;
    }
    let supplied = std::cell::RefCell::new(FxOrderSet::default());
    any_over_type(db, env, declared, false, |ty: Type<'db>| {
        if let Type::TypeVar(typevar) = ty
            && is_supplied(typevar)
        {
            // `Callable[P, str]` names `P` through `P.args` and `P.kwargs`, but it is `P` a
            // call solves
            let typevar = if typevar.paramspec_attr(db).is_some() {
                typevar.without_paramspec_attr(db)
            } else {
                typevar
            };
            supplied.borrow_mut().insert(typevar);
        }
        false
    });
    let supplied = supplied.into_inner();
    if supplied.is_empty() {
        return false;
    }
    // solved the way a call that leaves the argument out and passes nothing else is solved, so
    // that a default this accepts is one such a call accepts too
    let constraints = ConstraintSetBuilder::new();
    let mut builder = SpecializationBuilder::new(
        db,
        env,
        &constraints,
        GenericContext::from_typevar_instances(db, env, supplied),
    );
    if builder.infer(declared, default).is_err() {
        return false;
    }
    let Ok(inference) = builder.build_inference_with(ReportDiagnostics::No, |_, _| None) else {
        return false;
    };
    let specialization = inference.merged_specialization(db);
    default.is_assignable_to(db, env, declared.apply_specialization(db, specialization))
}

/// whether `ty` names a type variable `is_supplied` accepts where that type variable is free
///
/// a generic function or callable inside `ty` binds its own type variables, so the default
/// `lambda: f` — whose type names `f`'s own generic signature — does not name `f`'s `T` at all
fn names_free_typevar<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
    is_supplied: &dyn Fn(BoundTypeVarInstance<'db>) -> bool,
) -> bool {
    struct FreeTypeVarVisitor<'db, 'a> {
        env: &'a ProgramEnvironment<'db>,
        is_supplied: &'a dyn Fn(BoundTypeVarInstance<'db>) -> bool,
        bound: std::cell::RefCell<Vec<GenericContext<'db>>>,
        recursion_guard: TypeCollector<'db>,
        found: std::cell::Cell<bool>,
    }

    impl<'db> FreeTypeVarVisitor<'db, '_> {
        /// walks a generic signature with the type variables its own contexts bind set aside
        fn visit_binding(
            &self,
            contexts: impl IntoIterator<Item = GenericContext<'db>>,
            walk: impl FnOnce(),
        ) {
            let depth = self.bound.borrow().len();
            self.bound.borrow_mut().extend(contexts);
            walk();
            self.bound.borrow_mut().truncate(depth);
        }
    }

    impl<'db> TypeVisitor<'db> for FreeTypeVarVisitor<'db, '_> {
        fn program_environment(&self) -> &ProgramEnvironment<'db> {
            self.env
        }

        fn should_visit_lazy_type_attributes(&self) -> bool {
            false
        }

        fn visit_type(&self, db: &'db dyn Db, ty: Type<'db>) {
            if self.found.get() {
                return;
            }
            if let Type::TypeVar(typevar) = ty
                && (self.is_supplied)(typevar)
                && !self
                    .bound
                    .borrow()
                    .iter()
                    .any(|context| context.contains(db, typevar.identity(db)))
            {
                self.found.set(true);
                return;
            }
            walk_type_with_recursion_guard(db, ty, self, &self.recursion_guard);
        }

        fn visit_function_type(&self, db: &'db dyn Db, function: FunctionType<'db>) {
            let contexts = function
                .signature(db)
                .overloads
                .iter()
                .filter_map(|signature| signature.generic_context)
                .collect::<SmallVec<[GenericContext<'db>; 1]>>();
            self.visit_binding(contexts, || walk_function_type(db, function, self));
        }

        fn visit_callable_type(&self, db: &'db dyn Db, callable: CallableType<'db>) {
            let contexts = callable
                .signatures(db)
                .iter()
                .filter_map(|signature| signature.generic_context)
                .collect::<SmallVec<[GenericContext<'db>; 1]>>();
            self.visit_binding(contexts, || walk_callable_type(db, callable, self));
        }
    }

    let visitor = FreeTypeVarVisitor {
        env,
        is_supplied,
        bound: std::cell::RefCell::default(),
        recursion_guard: TypeCollector::default(),
        found: std::cell::Cell::new(false),
    };
    visitor.visit_type(db, ty);
    visitor.found.get()
}

/// the annotation of a written parameter, as its default is related to it
fn parameter_declared_type<'db>(
    db: &'db dyn Db,
    parameter: Definition<'db>,
) -> Option<(Definition<'db>, Type<'db>)> {
    let DefinitionKind::Parameter(ParameterDefinitionNodeKind::Parameter(node, _)) =
        parameter.kind(db)
    else {
        return None;
    };
    let function = parameter.scope(db).node(db).as_function()?;
    let program_file = parameter.program_file(db);
    let function = semantic_index(db, program_file).expect_single_definition(db, function);
    let module = parsed_module(db, program_file.python_file(db)).load(db);
    let node = node.node(&module);
    node.default()?;
    let annotation = node.parameter.annotation()?;
    let env = ProgramEnvironment::from_definition(function);
    Some((
        function,
        function_signature_expression_type(db, function, annotation).erase_overlapping(db, &env),
    ))
}

/// basedpython: how `parameter`'s written default relates to its written annotation. this is the
/// one decision both the definition, which reports a default no specialization fits, and every
/// call that leaves the argument out, which passes an initialising default in its place, read
#[salsa::tracked(
    returns(copy),
    cycle_initial=|_, id, _, _| DefaultFit::Initialises(Type::divergent(id)),
    cycle_fn=|db, cycle, previous: &DefaultFit<'db>, value: DefaultFit<'db>, parameter: Definition<'db>| {
        // a default can name the function it belongs to, `def g[T](x: T = lambda: g())`, and
        // then each round of solving `T` from it nests the previous round's answer
        match (*previous, value) {
            (DefaultFit::Initialises(previous), DefaultFit::Initialises(value)) => {
                DefaultFit::Initialises(value.cycle_normalized(
                    db,
                    &ProgramEnvironment::from_definition(parameter),
                    previous,
                    cycle,
                ))
            }
            _ => value,
        }
    },
    heap_size=ruff_memory_usage::heap_size
)]
pub(crate) fn default_fit<'db>(db: &'db dyn Db, parameter: Definition<'db>) -> DefaultFit<'db> {
    let Some((function, declared)) = parameter_declared_type(db, parameter) else {
        return DefaultFit::Every;
    };
    if is_placeholder_default(db, parameter) {
        return DefaultFit::Placeholder;
    }
    let env = ProgramEnvironment::from_definition(function);
    relate_default(
        db,
        &env,
        parameter,
        declared,
        parameter_default_type(db, parameter),
    )
}

/// basedpython: the type of `parameter`'s default, when that default initialises a type variable
/// of the parameter's annotation — a call that leaves such an argument out is solved and checked
/// as if the default had been passed in its place. see [`default_fit`]
///
/// this is what a call reads, and it is tracked so that the call depends on the answer rather
/// than on the source it is read from: editing a default that initialises nothing leaves every
/// call to its function alone
#[salsa::tracked(
    returns(copy),
    cycle_initial=|_, id, _, _| Some(Type::divergent(id)),
    cycle_fn=|db, cycle, previous: &Option<Type<'db>>, value: Option<Type<'db>>, parameter: Definition<'db>| {
        match (*previous, value) {
            (Some(previous), Some(value)) => Some(value.cycle_normalized(
                db,
                &ProgramEnvironment::from_definition(parameter),
                previous,
                cycle,
            )),
            _ => value,
        }
    },
    heap_size=ruff_memory_usage::heap_size
)]
pub(crate) fn initialising_default_type<'db>(
    db: &'db dyn Db,
    parameter: Definition<'db>,
) -> Option<Type<'db>> {
    let (function, declared) = parameter_declared_type(db, parameter)?;
    // an annotation without a type variable fits a default for every specialization or none, so
    // the default need not be inferred at all — which is what most calls come down to
    if !declared.has_typevar(db, &ProgramEnvironment::from_definition(function)) {
        return None;
    }
    match default_fit(db, parameter) {
        DefaultFit::Initialises(default) => Some(default),
        DefaultFit::Every | DefaultFit::Placeholder | DefaultFit::Never => None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub enum ParameterKind<'db> {
    /// Positional-only parameter, e.g. `def f(x, /): ...`
    PositionalOnly {
        /// Parameter name.
        ///
        /// It is possible for signatures to be defined in ways that leave positional-only parameters
        /// nameless (e.g. via `Callable` annotations).
        name: Option<Name>,
        default_type: Option<ParameterDefault<'db>>,
    },

    /// Positional-or-keyword parameter, e.g. `def f(x): ...`
    PositionalOrKeyword {
        /// Parameter name.
        name: Name,
        default_type: Option<ParameterDefault<'db>>,
    },

    /// Variadic parameter, e.g. `def f(*args): ...`
    Variadic {
        /// Parameter name.
        name: Name,
    },

    /// Keyword-only parameter, e.g. `def f(*, x): ...`
    KeywordOnly {
        /// Parameter name.
        name: Name,
        default_type: Option<ParameterDefault<'db>>,
    },

    /// Variadic keywords parameter, e.g. `def f(**kwargs): ...`
    KeywordVariadic {
        /// Parameter name.
        name: Name,
    },
}

impl<'db> ParameterKind<'db> {
    #[expect(clippy::ref_option)]
    fn cycle_normalized_default(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        current: &Option<ParameterDefault<'db>>,
        previous: &Option<ParameterDefault<'db>>,
        cycle: &salsa::Cycle,
    ) -> Option<ParameterDefault<'db>> {
        current.map(|current| {
            current.map_type(|ty| match previous.and_then(ParameterDefault::eager_type) {
                Some(previous) => ty.cycle_normalized(db, env, previous, cycle),
                None => ty.recursive_type_normalized(db, env, cycle),
            })
        })
    }

    fn cycle_normalized(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        previous: &Self,
        cycle: &salsa::Cycle,
    ) -> Self {
        match (self, previous) {
            (
                ParameterKind::PositionalOnly { name, default_type },
                ParameterKind::PositionalOnly {
                    default_type: prev_default,
                    ..
                },
            ) => ParameterKind::PositionalOnly {
                name: name.clone(),
                default_type: Self::cycle_normalized_default(
                    db,
                    env,
                    default_type,
                    prev_default,
                    cycle,
                ),
            },
            (
                ParameterKind::PositionalOrKeyword { name, default_type },
                ParameterKind::PositionalOrKeyword {
                    default_type: prev_default,
                    ..
                },
            ) => ParameterKind::PositionalOrKeyword {
                name: name.clone(),
                default_type: Self::cycle_normalized_default(
                    db,
                    env,
                    default_type,
                    prev_default,
                    cycle,
                ),
            },
            (
                ParameterKind::KeywordOnly { name, default_type },
                ParameterKind::KeywordOnly {
                    default_type: prev_default,
                    ..
                },
            ) => ParameterKind::KeywordOnly {
                name: name.clone(),
                default_type: Self::cycle_normalized_default(
                    db,
                    env,
                    default_type,
                    prev_default,
                    cycle,
                ),
            },
            // Variadic / KeywordVariadic have no types to normalize.
            // Also, if the current `ParameterKind` is different from `previous`, it means that `previous` is the cycle initial value,
            // and the current value should take precedence.
            _ => self.clone(),
        }
    }

    fn apply_type_mapping_impl<'a>(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        type_mapping: &TypeMapping<'a, 'db>,
        tcx: TypeContext<'db>,
        visitor: &ApplyTypeMappingVisitor<'_, 'db>,
    ) -> Self {
        let apply_to_default_type = |default_type: &Option<ParameterDefault<'db>>| {
            default_type.map(|default| match type_mapping {
                TypeMapping::ReplaceParameterDefaults => {
                    ParameterDefault::Inferred(Type::unknown())
                }
                // Defaults describe values, not the set of accepted arguments. Promoting the
                // enclosing callable must not widen those values.
                TypeMapping::Promote(..) => default,
                _ => default
                    .map_type(|ty| ty.apply_type_mapping_impl(db, env, type_mapping, tcx, visitor)),
            })
        };

        match self {
            Self::PositionalOnly { default_type, name } => Self::PositionalOnly {
                default_type: apply_to_default_type(default_type),
                name: name.clone(),
            },
            Self::PositionalOrKeyword { default_type, name } => Self::PositionalOrKeyword {
                default_type: apply_to_default_type(default_type),
                name: name.clone(),
            },
            Self::KeywordOnly { default_type, name } => Self::KeywordOnly {
                default_type: apply_to_default_type(default_type),
                name: name.clone(),
            },
            Self::Variadic { .. } | Self::KeywordVariadic { .. } => self.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::tests::{TestDb, setup_db};
    use crate::place::global_symbol;
    use crate::types::{FunctionType, KnownClass, LiteralValueType};
    use ruff_db::system::DbWithWritableSystem as _;
    use ty_python_core::ProgramFile;

    #[track_caller]
    fn get_function_f<'db>(db: &'db TestDb, file: &'static str) -> FunctionType<'db> {
        let module = ruff_db::files::system_path_to_file(db, file).unwrap();
        let module = ProgramFile::new(db, module, db.program_environment().program(db));
        global_symbol(db, module, "f")
            .place
            .expect_type()
            .expect_function_literal()
    }

    #[track_caller]
    fn assert_params<'db>(
        db: &'db dyn Db,
        signature: &Signature<'db>,
        expected: &[Parameter<'db>],
    ) {
        let without_definition = |parameter: &Parameter<'db>| {
            parameter
                .clone()
                .with_definition(None)
                .with_source_parameter_index(None)
                .with_optional_default_type(parameter.default_type(db))
        };
        assert_eq!(
            signature
                .parameters
                .iter()
                .map(without_definition)
                .collect::<Vec<_>>(),
            expected.iter().map(without_definition).collect::<Vec<_>>(),
        );
    }

    #[track_caller]
    fn assert_params_have_definitions(signature: &Signature<'_>) {
        for parameter in &signature.parameters {
            assert!(
                parameter.definition().is_some(),
                "source-backed parameter should have a definition"
            );
        }
    }

    #[test]
    fn paramspec_identity_specialization_preserves_source_positions() {
        for prefix in ["", "first: int, "] {
            let mut db = setup_db();
            db.write_dedented(
                "/src/a.py",
                &format!("def f[**P]({prefix}*args: P.args, **kwargs: P.kwargs) -> None: ..."),
            )
            .unwrap();
            let signature = get_function_f(&db, "/src/a.py")
                .literal(&db)
                .last_definition
                .signature(&db);
            let generic_context = signature.generic_context.expect("f has a ParamSpec");
            let expected_positions = (0..signature.parameters.len())
                .map(Some)
                .collect::<Vec<_>>();
            let specialized = CallableSignature::single(signature).apply_type_mapping_impl(
                &db,
                &TypeMapping::ApplySpecialization(ApplySpecialization::specialization(
                    generic_context.identity_specialization(&db),
                )),
                TypeContext::default(),
                &ApplyTypeMappingVisitor::new(&db.program_environment()),
            );

            assert_eq!(specialized.overloads.len(), 1);
            for signature in &specialized.overloads {
                assert_eq!(
                    signature
                        .parameters()
                        .iter()
                        .map(Parameter::source_parameter_index)
                        .collect::<Vec<_>>(),
                    expected_positions,
                );
            }
        }
    }

    #[test]
    fn always_satisfied_receiver_constraints_are_discarded() {
        let always = ReceiverConstraints::new(
            false,
            [(Type::any(), Type::object()), (Type::Never, Type::any())],
        );
        assert!(always.is_none());
        let impossible = ReceiverConstraints::new(true, []);
        assert!(impossible.is_some());
        assert_eq!(
            merge_receiver_constraints(always.as_ref(), impossible.as_ref()),
            impossible
        );
    }

    #[test]
    fn gradual_receiver_constraints_are_retained() {
        let gradual = ReceiverConstraints::new(false, [(Type::any(), Type::any())]);
        assert!(gradual.is_some());
        assert_eq!(merge_receiver_constraints(gradual.as_ref(), None), gradual);
        assert_eq!(
            merge_receiver_constraints(gradual.as_ref(), gradual.as_ref()),
            gradual
        );
    }

    #[test]
    fn materialization_can_discharge_receiver_constraints() {
        let db = setup_db();
        let env = db.program_environment();
        let gradual = ReceiverConstraints::new(false, [(Type::any(), Type::any())]).unwrap();
        for kind in [MaterializationKind::Top, MaterializationKind::Bottom] {
            assert!(
                gradual
                    .apply_type_mapping(
                        &db,
                        &env,
                        &TypeMapping::Materialize(kind),
                        TypeContext::default(),
                        &ApplyTypeMappingVisitor::new(&env),
                    )
                    .is_none()
            );
        }
    }

    #[test]
    fn empty() {
        let mut db = setup_db().without_inferred_signatures();
        db.write_dedented("/src/a.py", "def f(): ...").unwrap();
        let func = get_function_f(&db, "/src/a.py")
            .literal(&db)
            .last_definition;

        let sig = func.signature(&db);

        assert!(sig.return_ty.is_unknown());
        assert_params(&db, &sig, &[]);
    }

    #[test]
    #[allow(clippy::many_single_char_names)]
    fn full() {
        let mut db = setup_db().without_inferred_signatures();
        db.write_dedented(
            "/src/a.py",
            "
            from typing import Literal

            def f(a, b: int, c = 1, d: int = 2, /,
                  e = 3, f: Literal[4] = 4, *args: object,
                  g = 5, h: Literal[6] = 6, **kwargs: str) -> bytes: ...
            ",
        )
        .unwrap();
        let func = get_function_f(&db, "/src/a.py")
            .literal(&db)
            .last_definition;

        let sig = func.signature(&db);

        assert_eq!(
            sig.return_ty
                .display(&db, &db.program_environment())
                .to_string(),
            "bytes"
        );
        assert_params_have_definitions(&sig);
        assert_params(
            &db,
            &sig,
            &[
                Parameter::positional_only(Some(Name::new_static("a"))),
                Parameter::positional_only(Some(Name::new_static("b"))).with_annotated_type(
                    KnownClass::Int.to_instance(&db, &db.program_environment()),
                ),
                Parameter::positional_only(Some(Name::new_static("c")))
                    .with_default_type(Type::int_literal(1)),
                Parameter::positional_only(Some(Name::new_static("d")))
                    .with_annotated_type(
                        KnownClass::Int.to_instance(&db, &db.program_environment()),
                    )
                    .with_default_type(Type::int_literal(2)),
                Parameter::positional_or_keyword(Name::new_static("e"))
                    .with_default_type(Type::int_literal(3)),
                Parameter::positional_or_keyword(Name::new_static("f"))
                    .with_annotated_type(LiteralValueType::unpromotable(4).into())
                    .with_default_type(LiteralValueType::unpromotable(4).into()),
                Parameter::variadic(Name::new_static("args")).with_annotated_type(Type::object()),
                Parameter::keyword_only(Name::new_static("g"))
                    .with_default_type(Type::int_literal(5)),
                Parameter::keyword_only(Name::new_static("h"))
                    .with_annotated_type(LiteralValueType::unpromotable(6).into())
                    .with_default_type(LiteralValueType::unpromotable(6).into()),
                Parameter::keyword_variadic(Name::new_static("kwargs")).with_annotated_type(
                    KnownClass::Str.to_instance(&db, &db.program_environment()),
                ),
            ],
        );
    }

    #[test]
    fn not_deferred() {
        let mut db = setup_db();
        db.write_dedented(
            "/src/a.py",
            "
            class A: ...
            class B: ...

            alias = A

            def f(a: alias): ...

            alias = B
            ",
        )
        .unwrap();
        let func = get_function_f(&db, "/src/a.py")
            .literal(&db)
            .last_definition;

        let sig = func.signature(&db);

        let [
            Parameter {
                annotated_type,
                kind: ParameterKind::PositionalOrKeyword { name, .. },
                ..
            },
        ] = sig.parameters.as_slice()
        else {
            panic!("expected one positional-or-keyword parameter");
        };
        assert_eq!(name, "a");
        // Parameter resolution not deferred; we should see A not B
        assert_eq!(
            annotated_type
                .display(&db, &db.program_environment())
                .to_string(),
            "A"
        );
    }

    #[test]
    fn deferred_in_stub() {
        let mut db = setup_db();
        db.write_dedented(
            "/src/a.pyi",
            "
            class A: ...
            class B: ...

            alias = A

            def f(a: alias): ...

            alias = B
            ",
        )
        .unwrap();
        let func = get_function_f(&db, "/src/a.pyi")
            .literal(&db)
            .last_definition;

        let sig = func.signature(&db);

        let [
            Parameter {
                annotated_type,
                kind: ParameterKind::PositionalOrKeyword { name, .. },
                ..
            },
        ] = sig.parameters.as_slice()
        else {
            panic!("expected one positional-or-keyword parameter");
        };
        assert_eq!(name, "a");
        // Parameter resolution deferred:
        assert_eq!(
            annotated_type
                .display(&db, &db.program_environment())
                .to_string(),
            "A | B"
        );
    }

    #[test]
    fn generic_not_deferred() {
        let mut db = setup_db();
        db.write_dedented(
            "/src/a.py",
            "
            class A: ...
            class B: ...

            alias = A

            def f[T](a: alias, b: T) -> T: ...

            alias = B
            ",
        )
        .unwrap();
        let func = get_function_f(&db, "/src/a.py")
            .literal(&db)
            .last_definition;

        let sig = func.signature(&db);

        let [
            Parameter {
                annotated_type: a_annotated_ty,
                kind: ParameterKind::PositionalOrKeyword { name: a_name, .. },
                ..
            },
            Parameter {
                annotated_type: b_annotated_ty,
                kind: ParameterKind::PositionalOrKeyword { name: b_name, .. },
                ..
            },
        ] = sig.parameters.as_slice()
        else {
            panic!("expected two positional-or-keyword parameters");
        };
        assert_eq!(a_name, "a");
        assert_eq!(b_name, "b");
        assert_eq!(
            a_annotated_ty
                .display(&db, &db.program_environment())
                .to_string(),
            "A"
        );
        assert_eq!(
            b_annotated_ty
                .display(&db, &db.program_environment())
                .to_string(),
            "T@f"
        );
    }

    #[test]
    fn generic_deferred_in_stub() {
        let mut db = setup_db();
        db.write_dedented(
            "/src/a.pyi",
            "
            class A: ...
            class B: ...

            alias = A

            def f[T](a: alias, b: T) -> T: ...

            alias = B
            ",
        )
        .unwrap();
        let func = get_function_f(&db, "/src/a.pyi")
            .literal(&db)
            .last_definition;

        let sig = func.signature(&db);

        let [
            Parameter {
                annotated_type: a_annotated_ty,
                kind: ParameterKind::PositionalOrKeyword { name: a_name, .. },
                ..
            },
            Parameter {
                annotated_type: b_annotated_ty,
                kind: ParameterKind::PositionalOrKeyword { name: b_name, .. },
                ..
            },
        ] = sig.parameters.as_slice()
        else {
            panic!("expected two positional-or-keyword parameters");
        };
        assert_eq!(a_name, "a");
        assert_eq!(b_name, "b");
        // Parameter resolution deferred:
        assert_eq!(
            a_annotated_ty
                .display(&db, &db.program_environment())
                .to_string(),
            "A | B"
        );
        assert_eq!(
            b_annotated_ty
                .display(&db, &db.program_environment())
                .to_string(),
            "T@f"
        );
    }

    #[test]
    fn external_signature_no_decorator() {
        let mut db = setup_db();
        db.write_dedented(
            "/src/a.py",
            "
            def f(a: int) -> int: ...
            ",
        )
        .unwrap();
        let func = get_function_f(&db, "/src/a.py");

        let overload = func.literal(&db).last_definition;
        let expected_sig = overload.signature(&db);

        // With no decorators, internal and external signature are the same
        assert_eq!(
            func.signature(&db),
            &CallableSignature::single(expected_sig)
        );
    }
}

/// basedpython: which side of a relation a parameter list is on, which decides how the
/// calls it does not have to accept are approximated.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ParametersSide {
    /// The parameters of the more specific signature, which must accept every call the target
    /// accepts. Leaving a call out of its tuple only rejects code that would have been fine.
    Source,
    /// The parameters of the signature being satisfied. Every call it promises must be in its
    /// tuple, so a parameter list whose calls this cannot describe has no tuple at all.
    Target,
}

/// basedpython: whether a parameter list takes whole repetitions of several types, as
/// `*args: *((int, str) * int)` does, or several runs, as `*args: *(*: int, *: str)` does.
fn has_repeated_variadic<'db>(db: &'db dyn Db, parameters: &Parameters<'db>) -> bool {
    parameters.variadic().is_some_and(|(_, parameter)| {
        parameter.has_starred_annotation()
            && parameter
                .annotated_type()
                .exact_tuple_instance_spec(db)
                .is_some_and(|tuple| match tuple.as_ref() {
                    TupleSpec::Variable(variable) => {
                        matches!(
                            variable.variable(),
                            VariableSegment::Repeated(_) | VariableSegment::Several(_)
                        )
                    }
                    TupleSpec::Fixed(_) => false,
                })
    })
}

/// basedpython: the tuples of positional arguments a parameter list accepts.
///
/// Returns `None` when the calls a parameter list accepts are not described by its positional
/// shape alone: a required keyword-only parameter means it cannot be called positionally at
/// all, and a target that can be called by keyword, or with a parameter left to its default,
/// accepts calls this tuple would leave out.
fn positional_call_tuple<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    parameters: &Parameters<'db>,
    side: ParametersSide,
) -> Option<TupleSpec<'db>> {
    let mut builder = TupleSpecBuilder::with_capacity(parameters.len());
    for parameter in parameters {
        match parameter.kind() {
            ParameterKind::PositionalOnly { .. } | ParameterKind::PositionalOrKeyword { .. } => {
                if side == ParametersSide::Target
                    && (parameter.has_default() || !parameter.is_positional_only())
                {
                    return None;
                }
                builder.push(parameter.annotated_type());
            }
            ParameterKind::Variadic { .. } => {
                let annotation = parameter.annotated_type();
                let tuple = match annotation {
                    _ if !parameter.has_starred_annotation() => {
                        Cow::Owned(TupleSpec::homogeneous(annotation))
                    }
                    Type::TypeVar(typevar) if typevar.is_typevartuple(db) => Cow::Owned(
                        TupleType::unpacked_typevartuple(db, env, typevar)
                            .tuple(db)
                            .clone(),
                    ),
                    _ => annotation.exact_tuple_instance_spec(db)?,
                };
                builder = builder.concat_in_order(db, env, &tuple);
            }
            ParameterKind::KeywordOnly { .. } => {
                if side == ParametersSide::Target || !parameter.has_default() {
                    return None;
                }
            }
            ParameterKind::KeywordVariadic { .. } => {
                if side == ParametersSide::Target {
                    return None;
                }
            }
        }
    }
    Some(builder.build())
}
