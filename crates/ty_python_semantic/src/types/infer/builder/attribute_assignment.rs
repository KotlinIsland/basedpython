use itertools::Itertools;
use ruff_python_ast as ast;
use ruff_text_size::{Ranged, TextRange};
use rustc_hash::FxHashMap;
use smallvec::{SmallVec, smallvec};

use super::{ArgumentsIter, MultiInferenceGuard, TypeInferenceBuilder};
use crate::place::{DefinedPlace, Definedness, Place, PlaceAndQualifiers, TypeOrigin};
use crate::types::attribute_write::{
    AttributeWriteRequirement, ClassAttributeWriteMember, DescriptorSetterDomain,
    ExplicitAttributeWriteRequirement, FallbackAttributeWriteRequirement,
    InstanceAttributeWriteMember, ProtocolMemberWriteRequirement, attribute_setattr_member,
    attribute_write_requirement, descriptor_setter_domain, instance_attribute_write_is_blocked,
    instance_setattr_dispatch, property_setter_returns_never,
};
use crate::types::call::{Bindings, CallArguments, CallDiagnosticOverride, CallError};
use crate::types::class::{DynamicNamedTupleLiteral, FrozenDataclassDispatch};
use crate::types::dedicated::pydantic;
use crate::types::diagnostic::{
    DEPRECATED, INVALID_ASSIGNMENT, INVALID_ATTRIBUTE_ACCESS, MISSING_ATTRIBUTE, MISSING_SLOT,
    report_bad_dunder_set_call, report_bool_as_int, report_invalid_attribute_assignment,
    report_possibly_missing_attribute,
};
use crate::types::safe_variance::private_member_view;
use crate::types::{
    CallDunderError, DisplaySettings, MemberLookupPolicy, PropertyDeprecations, Type, TypeContext,
    TypeQualifiers, UnionType,
};
use crate::{Db, ProgramEnvironment};

impl<'db> TypeInferenceBuilder<'db, '_> {
    /// Make sure that the attribute assignment `obj.attribute = value` is valid.
    ///
    /// `target` is the node for the left-hand side, `object_ty` is the type of `obj`, `attribute` is
    /// the name of the attribute being assigned, `value` is the right-hand side, and `infer_value_ty`
    /// infers its type with the supplied context. If the assignment is invalid, emit diagnostics.
    pub(super) fn validate_attribute_assignment(
        &mut self,
        target: &ast::ExprAttribute,
        value: &ast::Expr,
        object_ty: Type<'db>,
        attribute: &str,
        infer_value_ty: &mut dyn FnMut(&mut Self, TypeContext<'db>) -> Type<'db>,
        emit_diagnostics: bool,
    ) -> bool {
        let env = self.program_environment();
        let db = self.db();

        // what a type form holds has no attribute the checker can promise, to read or to write
        if object_ty.holds_type_form(db) {
            if emit_diagnostics
                && let Some(builder) = self.context.report_lint(&MISSING_ATTRIBUTE, target)
            {
                builder.into_diagnostic(format_args!(
                    "Object of type `{}` has no attribute `{attribute}`",
                    object_ty.display(db, env),
                ));
            }
            return false;
        }

        // basedpython: a visibility keyword draws the same boundary around a
        // write as around a read
        if emit_diagnostics {
            self.validate_member_visibility(target, object_ty);
        }

        // basedpython use-site variance: writes to an attribute typed with a
        // covariantly-projected (`out`) typevar are statically rejected. The
        // attribute's declared type on the unspecialized class is inspected
        // for any covariantly-projected typevar; if found, the projected T
        // would substitute to `Never` here, so no value can satisfy the write.
        if super::attribute_has_covariant_projected_typevar(db, env, object_ty, attribute) {
            let value_ty = infer_value_ty(self, TypeContext::default());
            if emit_diagnostics
                && let Some(builder) = self.context.report_lint(&INVALID_ASSIGNMENT, target)
            {
                builder.into_diagnostic(format_args!(
                    "Cannot assign value of type `{}` to attribute `{attribute}` on \
                     covariantly-projected object of type `{}`",
                    value_ty.display(db, env),
                    object_ty.display(db, env),
                ));
            }
            return false;
        }

        // basedpython safe variance: a private member does not specialize, and the class's own
        // receiver is the implicit `self` however it is annotated — so the write is required
        // against the class's own view of itself, not the one `self` was widened to. Swapping the
        // receiver rather than the requirement keeps `Final`, `ClassVar`, descriptors and property
        // setters working. Every other receiver is a widened view, and `attribute_write_requirement`
        // erases those itself
        let write_receiver = if self.is_own_receiver_attribute(target) {
            private_member_view(db, env, object_ty, attribute)
                .map_or(object_ty, |view| view.own_view)
        } else {
            object_ty
        };

        let requirement = attribute_write_requirement(db, env, write_receiver, attribute, None);
        let mut deprecation = (emit_diagnostics && self.context.is_lint_enabled(&DEPRECATED))
            .then_some(AttributeDeprecation::Missing);
        let mut evaluator = AssignmentAttributeWriteEvaluator {
            builder: self,
            target,
            value,
            object_ty,
            attribute,
            infer_value_ty: MultiInferenceGuard::new(infer_value_ty),
        };
        let valid = evaluator.evaluate(&requirement, emit_diagnostics, deprecation.as_mut());
        if let Some(AttributeDeprecation::Deprecated(properties)) = deprecation {
            self.check_deprecated_property(target, properties, ast::ExprContext::Store);
        }
        valid
    }
}

enum AssignmentAttributeWriteDiagnostic<'db> {
    InvalidCompositeAssignment {
        object_ty: Type<'db>,
        value_ty: Type<'db>,
    },
    /// basedpython: the elements of a union receiver would build different anonymous named
    /// tuples from a plain tuple literal in the value
    DifferentAnonNamedTuples {
        object_ty: Type<'db>,
    },
    CannotAssign,
    CannotAssignToClassVar,
    TerminalSetAttr {
        member_exists: bool,
        is_read_only: bool,
    },
    TerminalDescriptor,
    BadDunderSet {
        failure: CallError<'db>,
        descriptor_ty: Type<'db>,
    },
    PossiblyMissing,
    BadSetAttr {
        value_ty: Type<'db>,
        failure: CallError<'db>,
    },
    Unresolved {
        with_period: bool,
    },
    CannotAssignToInstanceAttribute,
}

#[derive(Clone, Copy)]
enum ContextualInference {
    Commit,
    Speculate,
}

/// Whether a resolved write target contributes or suppresses a property deprecation.
#[derive(Clone, Copy)]
enum AttributeDeprecation<'db> {
    /// No declared member provides an alternative to another member's deprecated accessor.
    Missing,
    /// A non-deprecated member can provide the implementation in an intersection.
    NotDeprecated,
    /// Accessor deprecations checked at the assignment site.
    Deprecated(PropertyDeprecations<'db>),
}

impl<'db> AttributeDeprecation<'db> {
    /// Inspect a resolved requirement without inferring or validating the assigned value.
    /// Composite requirements need further attribute lookups.
    fn from_requirement(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        requirement: &AttributeWriteRequirement<'db>,
        attribute: &str,
    ) -> Self {
        match requirement {
            AttributeWriteRequirement::All {
                element_tys,
                receiver,
                ..
            } => element_tys.iter().fold(Self::Missing, |deprecation, ty| {
                let requirement = attribute_write_requirement(db, env, *ty, attribute, *receiver);
                deprecation.union(db, Self::from_requirement(db, env, &requirement, attribute))
            }),
            AttributeWriteRequirement::Any {
                element_tys,
                receiver,
                ..
            } => {
                let mut deprecation = Self::Missing;
                for ty in element_tys {
                    let requirement =
                        attribute_write_requirement(db, env, *ty, attribute, *receiver);
                    deprecation = deprecation
                        .intersection(db, Self::from_requirement(db, env, &requirement, attribute));
                    if matches!(deprecation, Self::NotDeprecated) {
                        break;
                    }
                }
                deprecation
            }
            AttributeWriteRequirement::ProtocolMember {
                write: Some(ProtocolMemberWriteRequirement::Descriptor { descriptor_ty, .. }),
                ..
            }
            | AttributeWriteRequirement::Instance {
                member:
                    InstanceAttributeWriteMember::Explicit {
                        member: ExplicitAttributeWriteRequirement::Descriptor { descriptor_ty, .. },
                        ..
                    },
                ..
            }
            | AttributeWriteRequirement::Class {
                member:
                    ClassAttributeWriteMember::Explicit {
                        member: ExplicitAttributeWriteRequirement::Descriptor { descriptor_ty, .. },
                        ..
                    },
                ..
            } if let Some(properties) = descriptor_ty.property_deprecations(db) => {
                Self::Deprecated(properties)
            }
            AttributeWriteRequirement::Instance {
                member: InstanceAttributeWriteMember::SetAttr,
                ..
            }
            | AttributeWriteRequirement::Class {
                member: ClassAttributeWriteMember::Unresolved { .. },
                ..
            }
            | AttributeWriteRequirement::Module(None) => Self::Missing,
            _ => Self::NotDeprecated,
        }
    }

    /// A union can invoke either target, so either target can contribute a deprecation.
    fn union(self, db: &'db dyn Db, other: Self) -> Self {
        match (self, other) {
            (Self::Deprecated(left), Self::Deprecated(right)) => {
                Self::Deprecated(left.union(db, right))
            }
            (deprecated @ Self::Deprecated(_), _) | (_, deprecated @ Self::Deprecated(_)) => {
                deprecated
            }
            (Self::NotDeprecated, _) | (_, Self::NotDeprecated) => Self::NotDeprecated,
            (Self::Missing, Self::Missing) => Self::Missing,
        }
    }

    /// An intersection can use a non-deprecated member instead, but an absent member cannot
    /// provide an alternative implementation.
    fn intersection(self, db: &'db dyn Db, other: Self) -> Self {
        match (self, other) {
            (Self::NotDeprecated, _) | (_, Self::NotDeprecated) => Self::NotDeprecated,
            (Self::Deprecated(left), Self::Deprecated(right)) => {
                Self::Deprecated(left.intersection(db, right))
            }
            (Self::Missing, other) | (other, Self::Missing) => other,
        }
    }
}

struct AssignmentAttributeWriteEvaluator<'a, 'db, 'ast, 'infer> {
    builder: &'a mut TypeInferenceBuilder<'db, 'ast>,
    target: &'a ast::ExprAttribute,
    value: &'a ast::Expr,
    object_ty: Type<'db>,
    attribute: &'a str,
    infer_value_ty: MultiInferenceGuard<'db, 'ast, 'infer>,
}

impl<'db> AssignmentAttributeWriteEvaluator<'_, 'db, '_, '_> {
    fn infer_value(&mut self, tcx: TypeContext<'db>, emit_diagnostics: bool) -> Type<'db> {
        if emit_diagnostics {
            self.infer_value_ty.infer_loud(self.builder, tcx)
        } else {
            self.infer_value_ty.infer_silent(self.builder, tcx)
        }
    }

    /// the context the assigned value is recorded with, when the write is checked against
    /// `write_type`.
    ///
    /// the check re-infers the value with `write_type` as its context, so in a `.py` file the
    /// recorded type only ever loses precision by leaving it out. in a `.by` file what a
    /// literal *is* can depend on its context — a plain tuple literal written where an
    /// anonymous named tuple is declared is built as one — so the value is recorded as what
    /// it was checked as, which is what the transpiler builds
    fn commit_context(&self, write_type: Option<Type<'db>>) -> TypeContext<'db> {
        if self.builder.is_basedpython_file() {
            TypeContext::preference(write_type)
        } else {
            TypeContext::default()
        }
    }

    /// the anonymous named tuple each plain tuple literal in the value is built as, inferred
    /// against `write_type`
    fn constructions_against(
        &mut self,
        write_type: Type<'db>,
    ) -> Vec<(TextRange, DynamicNamedTupleLiteral<'db>)> {
        let value = self.value;
        self.infer_value_ty.infer_silent_with(
            self.builder,
            TypeContext::preference(Some(write_type)),
            |speculative| speculative.anon_named_tuple_constructions(value),
        )
    }

    /// Infer the value again using the context that succeeded.
    ///
    /// The earlier inference was only a trial, so its result was not saved.
    fn infer_with_last_context(&mut self, emit_diagnostics: bool) -> Type<'db> {
        self.infer_value(self.infer_value_ty.last_tcx(), emit_diagnostics)
    }

    /// Infer an attribute-assignment value using the context provided by `__setattr__`, then
    /// validate the synthesized setter call and return both its result and the inferred value type.
    ///
    /// ```python
    /// from collections.abc import Callable
    ///
    /// class Custom:
    ///     def __setattr__(self, name: str, value: Callable[[int], int]) -> None: ...
    ///
    /// instance = Custom()
    /// instance.callback = lambda value: value + 1  # `value` is inferred as `int`.
    /// ```
    fn infer_and_try_call_setattr(
        &mut self,
        setattr_member: PlaceAndQualifiers<'db>,
        emit_diagnostics: bool,
    ) -> (Result<Bindings<'db>, CallDunderError<'db>>, Type<'db>) {
        let db = self.builder.db();
        let name_ty = Type::string_literal(db, self.attribute);
        let ast_arguments = [
            ast::ArgOrKeyword::Arg(self.target.value.as_ref()),
            ast::ArgOrKeyword::Arg(self.value),
        ];
        let mut call_arguments = CallArguments::positional([name_ty, Type::unknown()]);
        let setattr_result = self.builder.infer_and_try_call_dunder_member(
            setattr_member,
            ArgumentsIter::synthesized(&ast_arguments),
            &mut call_arguments,
            &mut |builder, (argument_index, _, tcx)| {
                if argument_index == 0 {
                    name_ty
                } else {
                    self.infer_value_ty.infer_silent(builder, tcx)
                }
            },
            TypeContext::default(),
        );
        let value_ty = self.infer_with_last_context(emit_diagnostics);
        (setattr_result, value_ty)
    }

    /// Validate the assignment and optionally record its accessor deprecations.
    /// After validation short-circuits, a pure collector inspects the remaining alternatives
    /// without changing the inference context selected for the assigned value.
    /// When provided, `deprecation` receives the result even if validation fails.
    fn evaluate(
        &mut self,
        requirement: &AttributeWriteRequirement<'db>,
        emit_diagnostics: bool,
        mut deprecation: Option<&mut AttributeDeprecation<'db>>,
    ) -> bool {
        let db = self.builder.db();
        let env = self.builder.program_environment();
        if let Some(deprecation) = deprecation.as_deref_mut() {
            *deprecation = match requirement {
                AttributeWriteRequirement::All { .. } | AttributeWriteRequirement::Any { .. } => {
                    AttributeDeprecation::Missing
                }
                _ => AttributeDeprecation::from_requirement(db, env, requirement, self.attribute),
            };
        }

        match requirement {
            AttributeWriteRequirement::All {
                object_ty,
                element_tys,
                receiver,
            } => {
                let attribute = self.attribute;
                let by = self.builder.is_basedpython_file();
                // each element's declaration, where it has one. in a `.by` file the value is
                // recorded against the declaration the elements share, if they share one
                let write_types: Vec<Option<Type<'db>>> = if by {
                    element_tys
                        .iter()
                        .map(|ty| {
                            attribute_write_requirement(db, env, *ty, attribute, *receiver)
                                .write_type(db, env)
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                // one value reaches whichever element the receiver is, and a plain tuple
                // literal in it is built as the anonymous named tuple its expected type
                // names. each element is still checked against its own declaration, so where
                // the declarations differ, no two elements may build different classes from
                // one literal; the value is recorded against the declarations of those that
                // build one, which then builds it. a class built where another element builds
                // none is one that element accepts too: it is a subtype of the plain tuple.
                // where they share a declaration, it is recorded against that one
                let shared = write_types.iter().all_equal_value().ok().copied().flatten();
                let mut builds_apart = false;
                let tcx = if shared.is_some() {
                    self.commit_context(shared)
                } else {
                    let mut built = FxHashMap::default();
                    let mut building = Vec::new();
                    for write_type in write_types.iter().flatten() {
                        let constructions = self.constructions_against(*write_type);
                        if !constructions.is_empty() {
                            building.push(*write_type);
                        }
                        for (range, class) in constructions {
                            builds_apart |= built
                                .insert(range, class)
                                .is_some_and(|earlier| earlier != class);
                        }
                    }
                    if builds_apart || building.is_empty() {
                        TypeContext::default()
                    } else {
                        self.commit_context(Some(UnionType::from_elements(db, env, building)))
                    }
                };
                let value_ty = self.infer_value(tcx, emit_diagnostics);
                let mut requirements = element_tys
                    .iter()
                    .map(|ty| attribute_write_requirement(db, env, *ty, attribute, *receiver));
                let valid = requirements.by_ref().all(|requirement| {
                    let mut current = AttributeDeprecation::Missing;
                    let valid = self.evaluate(
                        &requirement,
                        false,
                        deprecation.as_ref().map(|_| &mut current),
                    );
                    if let Some(deprecation) = deprecation.as_deref_mut() {
                        *deprecation = deprecation.union(db, current);
                    }
                    valid
                });
                if let Some(deprecation) = deprecation {
                    *deprecation = requirements.fold(*deprecation, |deprecation, requirement| {
                        deprecation.union(
                            db,
                            AttributeDeprecation::from_requirement(
                                db,
                                env,
                                &requirement,
                                attribute,
                            ),
                        )
                    });
                }
                if builds_apart {
                    if emit_diagnostics {
                        self.report(
                            AssignmentAttributeWriteDiagnostic::DifferentAnonNamedTuples {
                                object_ty: *object_ty,
                            },
                        );
                    }
                    return false;
                }
                if valid {
                    self.validate_composite_final_assignment(*object_ty, emit_diagnostics);
                } else if emit_diagnostics {
                    self.report(
                        AssignmentAttributeWriteDiagnostic::InvalidCompositeAssignment {
                            object_ty: *object_ty,
                            value_ty,
                        },
                    );
                }
                valid
            }
            AttributeWriteRequirement::Any {
                object_ty,
                element_tys,
                receiver,
            } => {
                let attribute = self.attribute;
                let mut requirements = element_tys
                    .iter()
                    .map(|ty| attribute_write_requirement(db, env, *ty, attribute, *receiver));
                let valid = requirements.by_ref().any(|requirement| {
                    let mut current = AttributeDeprecation::Missing;
                    let valid = self.evaluate(
                        &requirement,
                        false,
                        deprecation.as_ref().map(|_| &mut current),
                    );
                    if let Some(deprecation) = deprecation.as_deref_mut() {
                        *deprecation = deprecation.intersection(db, current);
                    }
                    valid
                });
                if let Some(deprecation) = deprecation {
                    while !matches!(deprecation, AttributeDeprecation::NotDeprecated)
                        && let Some(requirement) = requirements.next()
                    {
                        *deprecation = deprecation.intersection(
                            db,
                            AttributeDeprecation::from_requirement(
                                db,
                                env,
                                &requirement,
                                attribute,
                            ),
                        );
                    }
                }
                if valid {
                    self.infer_with_last_context(emit_diagnostics);
                    self.validate_composite_final_assignment(*object_ty, emit_diagnostics);
                } else {
                    let value_ty = self.infer_value(TypeContext::default(), emit_diagnostics);
                    if emit_diagnostics {
                        self.report(
                            AssignmentAttributeWriteDiagnostic::InvalidCompositeAssignment {
                                object_ty: *object_ty,
                                value_ty,
                            },
                        );
                    }
                }
                valid
            }
            AttributeWriteRequirement::Unconstrained => {
                self.infer_value(TypeContext::default(), emit_diagnostics);
                true
            }
            AttributeWriteRequirement::CannotAssign => {
                self.infer_value(TypeContext::default(), emit_diagnostics);
                if emit_diagnostics {
                    self.report(AssignmentAttributeWriteDiagnostic::CannotAssign);
                }
                false
            }
            AttributeWriteRequirement::Module(member) => {
                if let Some((write_ty, origin)) = member {
                    let value_ty = self.infer_value(
                        TypeContext::from_origin(*write_ty, *origin),
                        emit_diagnostics,
                    );
                    self.check_type_pair(value_ty, *write_ty, emit_diagnostics)
                } else {
                    self.infer_value(TypeContext::default(), emit_diagnostics);
                    if emit_diagnostics {
                        self.report(AssignmentAttributeWriteDiagnostic::Unresolved {
                            with_period: true,
                        });
                    }
                    false
                }
            }
            AttributeWriteRequirement::ProtocolMember {
                receiver_ty,
                write,
                qualifiers,
            } => match write {
                Some(ProtocolMemberWriteRequirement::AssignableTo(write_ty)) => {
                    let value_ty = self
                        .infer_value(TypeContext::preference(Some(*write_ty)), emit_diagnostics);
                    self.check_type_pair(value_ty, *write_ty, emit_diagnostics)
                }
                Some(ProtocolMemberWriteRequirement::Descriptor {
                    descriptor_ty,
                    domain,
                }) => {
                    let value_ty = self.infer_value(
                        TypeContext::preference(Some(domain.unwrap_or_else(Type::unknown))),
                        emit_diagnostics,
                    );
                    if let Some(domain) = domain
                        && !self.check_type_pair(value_ty, *domain, emit_diagnostics)
                    {
                        return false;
                    }
                    self.descriptor_write_alternatives(*descriptor_ty)
                        .all(|descriptor_ty| {
                            match self.evaluate_descriptor_write(
                                descriptor_ty,
                                *receiver_ty,
                                value_ty,
                                emit_diagnostics,
                            ) {
                                Some(Definedness::AlwaysDefined) => true,
                                Some(Definedness::PossiblyUndefined) => {
                                    if emit_diagnostics {
                                        self.report(
                                            AssignmentAttributeWriteDiagnostic::CannotAssign,
                                        );
                                    }
                                    false
                                }
                                None => false,
                            }
                        })
                }
                None => {
                    self.infer_value(TypeContext::default(), emit_diagnostics);
                    let reported_final = !qualifiers.contains(TypeQualifiers::CLASS_VAR)
                        && qualifiers.contains(TypeQualifiers::FINAL)
                        && !self.final_assignment_is_valid(
                            self.object_ty,
                            *qualifiers,
                            emit_diagnostics,
                        );
                    if emit_diagnostics && !reported_final {
                        self.report(if qualifiers.contains(TypeQualifiers::CLASS_VAR) {
                            AssignmentAttributeWriteDiagnostic::CannotAssignToClassVar
                        } else {
                            AssignmentAttributeWriteDiagnostic::CannotAssign
                        });
                    }
                    false
                }
            },
            AttributeWriteRequirement::Instance {
                object_ty,
                receiver,
                member,
            } => self.evaluate_instance(*object_ty, *receiver, member, emit_diagnostics),
            AttributeWriteRequirement::Class { object_ty, member } => {
                self.evaluate_class(*object_ty, member, emit_diagnostics)
            }
        }
    }

    fn check_type_pair(
        &mut self,
        value_ty: Type<'db>,
        target_ty: Type<'db>,
        emit_diagnostics: bool,
    ) -> bool {
        let env = self.builder.program_environment();
        let db = self.builder.db();
        if value_ty.is_assignable_to(db, env, target_ty) {
            if emit_diagnostics {
                report_bool_as_int(&self.builder.context, self.value, value_ty, target_ty);
            }
            return true;
        }
        // basedpython: an attribute assignment is a conversion site — an in-scope
        // conformance makes a conforming type assignable where a protocol is
        // declared, and a conversion dunder materializes the call. both sides ask
        // `value_conversions`, so neither can accept what the other cannot
        let file = self.builder.file();
        let model = crate::SemanticModel::new(db, self.builder.program_file());
        // the transpiler recovers the target type from the object's type alone, as the
        // type a write to the attribute is checked against. accept a conversion only when
        // that agrees with the type being enforced here — one arm of a union receiver can
        // enforce another, and a wrap built from the wrong one would be worse than the
        // plain error
        let conversions = if crate::types::conversions::attribute_write_type(
            db,
            env,
            self.object_ty,
            self.attribute,
        ) == Some(target_ty)
        {
            crate::types::conversions::value_conversions(
                db,
                env,
                file,
                self.value,
                target_ty,
                |expression| crate::HasType::inferred_type(expression, &model),
            )
        } else {
            Vec::new()
        };
        if let Some(((range, repair), rest)) = conversions.split_first() {
            if emit_diagnostics {
                crate::types::conversions::accept_conversion(&self.builder.context, *range, repair);
            } else {
                crate::types::conversions::record_conversion_uses(&self.builder.context, repair);
            }
            for (_, repair) in rest {
                crate::types::conversions::record_conversion_uses(&self.builder.context, repair);
            }
            return true;
        }
        if emit_diagnostics {
            report_invalid_attribute_assignment(
                &self.builder.context,
                self.target.range(),
                target_ty,
                value_ty,
                self.attribute,
            );
        }
        false
    }

    fn final_assignment_is_valid(
        &mut self,
        object_ty: Type<'db>,
        qualifiers: TypeQualifiers,
        emit_diagnostics: bool,
    ) -> bool {
        !(emit_diagnostics
            && self.builder.invalid_assignment_to_final_attribute(
                object_ty,
                self.target,
                self.attribute,
                qualifiers,
            ))
    }

    fn validate_composite_final_assignment(
        &mut self,
        object_ty: Type<'db>,
        emit_diagnostics: bool,
    ) {
        if emit_diagnostics {
            self.builder.validate_final_attribute_assignment(
                self.target,
                object_ty,
                self.attribute,
            );
        }
    }

    fn evaluate_instance(
        &mut self,
        object_ty: Type<'db>,
        receiver: Option<Type<'db>>,
        member: &InstanceAttributeWriteMember<'db>,
        emit_diagnostics: bool,
    ) -> bool {
        let db = self.builder.db();
        let env = self.builder.program_environment();

        let frozen_dataclass_dispatch =
            instance_setattr_dispatch(db, env, object_ty, self.attribute);
        let setattr_member =
            attribute_setattr_member(db, env, object_ty, receiver, frozen_dataclass_dispatch);

        let (setattr_result, value_ty) = if matches!(member, InstanceAttributeWriteMember::SetAttr)
            || matches!(
                frozen_dataclass_dispatch,
                Some(FrozenDataclassDispatch::Delegate(_))
            ) {
            self.infer_and_try_call_setattr(setattr_member, emit_diagnostics)
        } else {
            // a `.by` value is recorded as what it is checked as; elsewhere only an explicit
            // member's own context guides it
            let tcx = if self.builder.is_basedpython_file() {
                self.commit_context(member.write_type(db, env, receiver.unwrap_or(object_ty)))
            } else if let InstanceAttributeWriteMember::Explicit { member, .. } = member {
                self.explicit_member_type_context(member)
            } else {
                TypeContext::default()
            };
            let value_ty = self.infer_value(tcx, emit_diagnostics);
            let setattr_result = Type::try_call_dunder_member_impl(
                db,
                env,
                setattr_member.into(),
                &mut CallArguments::positional([
                    Type::string_literal(db, self.attribute),
                    value_ty,
                ]),
                TypeContext::default(),
            );
            (setattr_result, value_ty)
        };

        let assignment_blocked = instance_attribute_write_is_blocked(
            db,
            env,
            object_ty,
            member,
            self.attribute,
            &setattr_result,
            frozen_dataclass_dispatch,
        );

        if assignment_blocked {
            if emit_diagnostics {
                let pydantic_setattr =
                    pydantic::setattr_behavior(db, env, object_ty, self.attribute);
                let is_read_only =
                    matches!(pydantic_setattr, Some(pydantic::SetAttrBehavior::Frozen))
                        || !matches!(
                            frozen_dataclass_dispatch,
                            Some(FrozenDataclassDispatch::Delegate(_))
                        ) && match object_ty.class_member_with_policy(
                            db,
                            env,
                            "__setattr__",
                            MemberLookupPolicy::MRO_NO_OBJECT_FALLBACK,
                        ) {
                            PlaceAndQualifiers {
                                place: Place::Defined(DefinedPlace { ty, .. }),
                                ..
                            } => ty.is_callable_type(),
                            _ => false,
                        };
                let member_exists = !object_ty
                    .member(db, env, self.attribute)
                    .place
                    .is_undefined();
                self.report(AssignmentAttributeWriteDiagnostic::TerminalSetAttr {
                    member_exists,
                    is_read_only,
                });
            }
            return false;
        }

        match member {
            InstanceAttributeWriteMember::ClassVar => {
                if emit_diagnostics {
                    self.report(AssignmentAttributeWriteDiagnostic::CannotAssignToClassVar);
                }
                false
            }
            InstanceAttributeWriteMember::Explicit { member, fallback } => {
                if !self.final_assignment_is_valid(
                    receiver.unwrap_or(object_ty),
                    member.qualifiers(),
                    emit_diagnostics,
                ) {
                    return false;
                }
                if matches!(
                    frozen_dataclass_dispatch,
                    Some(FrozenDataclassDispatch::Delegate(_))
                ) && let Err(CallDunderError::CallError(kind, bindings, _)) = setattr_result
                {
                    if emit_diagnostics {
                        self.report(AssignmentAttributeWriteDiagnostic::BadSetAttr {
                            value_ty,
                            failure: CallError(kind, bindings),
                        });
                    }
                    return false;
                }
                let member_valid =
                    self.evaluate_explicit_member(member, value_ty, emit_diagnostics);
                if let Some(fallback) = fallback {
                    let fallback_valid = self.evaluate_instance_fallback(
                        receiver.unwrap_or(object_ty),
                        fallback,
                        value_ty,
                        emit_diagnostics,
                    );
                    member_valid && fallback_valid
                } else {
                    member_valid
                }
            }
            InstanceAttributeWriteMember::Instance(fallback) => self.evaluate_instance_fallback(
                receiver.unwrap_or(object_ty),
                fallback,
                value_ty,
                emit_diagnostics,
            ),
            InstanceAttributeWriteMember::SetAttr => match setattr_result {
                Ok(_) | Err(CallDunderError::PossiblyUnbound { .. }) => true,
                Err(CallDunderError::CallError(kind, bindings, _)) => {
                    if emit_diagnostics {
                        self.report(AssignmentAttributeWriteDiagnostic::BadSetAttr {
                            value_ty,
                            failure: CallError(kind, bindings),
                        });
                    }
                    false
                }
                Err(CallDunderError::MethodNotAvailable)
                    if matches!(
                        frozen_dataclass_dispatch,
                        Some(FrozenDataclassDispatch::Delegate(_))
                    ) =>
                {
                    true
                }
                Err(CallDunderError::MethodNotAvailable) => {
                    if emit_diagnostics {
                        self.report(AssignmentAttributeWriteDiagnostic::Unresolved {
                            with_period: false,
                        });
                    }
                    false
                }
            },
        }
    }

    fn evaluate_class(
        &mut self,
        object_ty: Type<'db>,
        member: &ClassAttributeWriteMember<'db>,
        emit_diagnostics: bool,
    ) -> bool {
        let db = self.builder.db();
        let env = self.builder.program_environment();
        match member {
            ClassAttributeWriteMember::Explicit { member, fallback } => {
                if !self.final_assignment_is_valid(object_ty, member.qualifiers(), emit_diagnostics)
                {
                    self.infer_value(TypeContext::default(), emit_diagnostics);
                    return false;
                }
                // a `.by` value is recorded as what it is checked as; elsewhere only an explicit
                // member's own context guides it
                let tcx = if self.builder.is_basedpython_file() {
                    self.commit_context(member.write_type(db, env, object_ty))
                } else {
                    self.explicit_member_type_context(member)
                };
                let value_ty = self.infer_value(tcx, emit_diagnostics);
                let member_valid =
                    self.evaluate_explicit_member(member, value_ty, emit_diagnostics);
                if let Some(fallback) = fallback {
                    let fallback_valid = self.evaluate_class_fallback(
                        object_ty,
                        fallback,
                        emit_diagnostics,
                        ContextualInference::Speculate,
                    );
                    member_valid && fallback_valid
                } else {
                    member_valid
                }
            }
            ClassAttributeWriteMember::ClassAttribute(fallback) => self.evaluate_class_fallback(
                object_ty,
                fallback,
                emit_diagnostics,
                ContextualInference::Commit,
            ),
            ClassAttributeWriteMember::Unresolved {
                has_instance_attribute,
            } => {
                let setattr_member = attribute_setattr_member(db, env, object_ty, None, None);
                let (setattr_result, value_ty) =
                    self.infer_and_try_call_setattr(setattr_member, emit_diagnostics);
                let setattr_returns_never = match &setattr_result {
                    Ok(bindings) => bindings.return_type(db, env).is_never(),
                    Err(error) => error.return_type(db, env).is_some_and(|ty| ty.is_never()),
                };
                if setattr_returns_never {
                    if emit_diagnostics {
                        self.report(AssignmentAttributeWriteDiagnostic::TerminalSetAttr {
                            member_exists: false,
                            is_read_only: false,
                        });
                    }
                    return false;
                }

                match setattr_result {
                    Ok(_) | Err(CallDunderError::PossiblyUnbound { .. }) => true,
                    Err(CallDunderError::CallError(kind, bindings, _)) => {
                        if emit_diagnostics {
                            self.report(AssignmentAttributeWriteDiagnostic::BadSetAttr {
                                value_ty,
                                failure: CallError(kind, bindings),
                            });
                        }
                        false
                    }
                    Err(CallDunderError::MethodNotAvailable) => {
                        if emit_diagnostics {
                            self.report(if *has_instance_attribute {
                                AssignmentAttributeWriteDiagnostic::CannotAssignToInstanceAttribute
                            } else {
                                AssignmentAttributeWriteDiagnostic::Unresolved { with_period: true }
                            });
                        }
                        false
                    }
                }
            }
        }
    }

    fn explicit_member_type_context(
        &self,
        requirement: &ExplicitAttributeWriteRequirement<'db>,
    ) -> TypeContext<'db> {
        if let ExplicitAttributeWriteRequirement::AssignableTo { ty, origin, .. } = requirement {
            let db = self.builder.db();
            let is_callable = ty.as_union().map_or(ty.is_callable_type(), |union| {
                union.elements(db).iter().all(Type::is_callable_type)
            });
            // When shadowing e.g. `def method(self, x: int): ...` with
            // `self.method = lambda x: str(x)`, infer `x` as `int` on the first pass.
            return if is_callable {
                TypeContext::from_origin(*ty, *origin)
            } else {
                TypeContext::default()
            };
        }
        if let ExplicitAttributeWriteRequirement::Descriptor {
            descriptor_ty,
            receiver_ty,
            ..
        } = requirement
            && let DescriptorSetterDomain::Known(write_ty) = descriptor_setter_domain(
                self.builder.db(),
                self.builder.program_environment(),
                *descriptor_ty,
                *receiver_ty,
            )
        {
            TypeContext::preference(Some(write_ty))
        } else {
            TypeContext::default()
        }
    }

    fn evaluate_explicit_member(
        &mut self,
        requirement: &ExplicitAttributeWriteRequirement<'db>,
        value_ty: Type<'db>,
        emit_diagnostics: bool,
    ) -> bool {
        match requirement {
            ExplicitAttributeWriteRequirement::Descriptor {
                descriptor_ty,
                receiver_ty,
                ..
            } => self
                .descriptor_write_alternatives(*descriptor_ty)
                .all(|descriptor_ty| {
                    self.evaluate_descriptor_write(
                        descriptor_ty,
                        *receiver_ty,
                        value_ty,
                        emit_diagnostics,
                    )
                    .is_some()
                }),
            ExplicitAttributeWriteRequirement::AssignableTo { ty, origin, .. } => {
                let value_ty = self.infer_value(TypeContext::from_origin(*ty, *origin), false);
                self.check_type_pair(value_ty, *ty, emit_diagnostics)
            }
        }
    }

    /// Yield each possible descriptor type so writes can be checked one alternative at a time.
    ///
    /// For example, if an attribute has type `IntDescriptor | StrDescriptor`, an assignment must
    /// satisfy both setters: either descriptor could be present at runtime. Checking them
    /// separately lets the caller stop and report the first alternative that rejects the write.
    fn descriptor_write_alternatives(
        &self,
        descriptor_ty: Type<'db>,
    ) -> impl Iterator<Item = Type<'db>> + use<'db> {
        let db = self.builder.db();
        let mut pending: SmallVec<[_; 1]> = smallvec![descriptor_ty];
        std::iter::from_fn(move || {
            while let Some(descriptor_ty) = pending.pop() {
                let descriptor_ty = descriptor_ty.resolve_type_alias(db);
                if let Type::Union(union) = descriptor_ty {
                    pending.extend(union.elements(db).iter().rev().copied());
                } else {
                    return Some(descriptor_ty);
                }
            }
            None
        })
    }

    /// Check the setter call and return whether the setter is always or only possibly present.
    /// Return `None` when the write fails, reporting the error if `emit_diagnostics` is enabled.
    ///
    /// For example, a descriptor can define `__set__(self, instance, value: int)` inside an
    /// `if flag:` block. Assigning an integer returns `Some(PossiblyUndefined)`: the call is valid
    /// when the setter exists, but the setter might be absent. An unconditional setter accepting
    /// the same value returns `Some(AlwaysDefined)`. Passing a string to either setter returns
    /// `None`, since the call is invalid when the setter exists.
    fn evaluate_descriptor_write(
        &mut self,
        descriptor_ty: Type<'db>,
        receiver_ty: Type<'db>,
        value_ty: Type<'db>,
        emit_diagnostics: bool,
    ) -> Option<Definedness> {
        let env = self.builder.program_environment();
        let db = self.builder.db();
        let setter_result = descriptor_ty.try_call_dunder_with_policy(
            db,
            env,
            "__set__",
            &mut CallArguments::positional([receiver_ty, value_ty]),
            TypeContext::default(),
            MemberLookupPolicy::REQUIRE_CONCRETE,
        );
        // `Never` supports arbitrary operations only because there can be no runtime value to
        // mutate; it is not a concrete descriptor with a terminal setter.
        let setter_returns_never = !descriptor_ty.is_never()
            && match &setter_result {
                Ok(bindings) => bindings.return_type(db, env).is_never(),
                Err(error) => error.return_type(db, env).is_some_and(|ty| ty.is_never()),
            };
        if setter_returns_never
            || property_setter_returns_never(db, env, descriptor_ty, receiver_ty, value_ty)
        {
            if emit_diagnostics {
                self.report(AssignmentAttributeWriteDiagnostic::TerminalDescriptor);
            }
            return None;
        }

        match setter_result {
            Ok(_) => Some(Definedness::AlwaysDefined),
            Err(CallDunderError::PossiblyUnbound { .. }) => Some(Definedness::PossiblyUndefined),
            Err(CallDunderError::CallError(kind, bindings, _)) => {
                if emit_diagnostics {
                    self.report(AssignmentAttributeWriteDiagnostic::BadDunderSet {
                        failure: CallError(kind, bindings),
                        descriptor_ty,
                    });
                }
                None
            }
            Err(CallDunderError::MethodNotAvailable) => {
                if emit_diagnostics {
                    self.report(AssignmentAttributeWriteDiagnostic::CannotAssign);
                }
                None
            }
        }
    }

    fn evaluate_instance_fallback(
        &mut self,
        object_ty: Type<'db>,
        requirement: &FallbackAttributeWriteRequirement<'db>,
        value_ty: Type<'db>,
        emit_diagnostics: bool,
    ) -> bool {
        match requirement {
            FallbackAttributeWriteRequirement::AssignableTo {
                ty,
                origin,
                qualifiers,
                possibly_missing,
            } => {
                if !self.final_assignment_is_valid(object_ty, *qualifiers, emit_diagnostics) {
                    return false;
                }
                // If the committed value already has the attribute's inferred type, we
                // can check assignability without inferring the value again. Speculative
                // writes still need to record the context for the eventual committed
                // inference.
                let value_ty =
                    if emit_diagnostics && *origin == TypeOrigin::Inferred && value_ty == *ty {
                        value_ty
                    } else {
                        self.infer_value(TypeContext::from_origin(*ty, *origin), false)
                    };
                let valid = self.check_type_pair(value_ty, *ty, emit_diagnostics);
                if *possibly_missing {
                    self.report(AssignmentAttributeWriteDiagnostic::PossiblyMissing);
                }
                valid
            }
            FallbackAttributeWriteRequirement::PossiblyMissing => {
                self.report(AssignmentAttributeWriteDiagnostic::PossiblyMissing);
                true
            }
        }
    }

    fn evaluate_class_fallback(
        &mut self,
        object_ty: Type<'db>,
        requirement: &FallbackAttributeWriteRequirement<'db>,
        emit_diagnostics: bool,
        inference: ContextualInference,
    ) -> bool {
        match requirement {
            FallbackAttributeWriteRequirement::AssignableTo {
                ty,
                origin,
                qualifiers,
                possibly_missing,
            } => {
                let value_ty = self.infer_value(
                    TypeContext::from_origin(*ty, *origin),
                    matches!(inference, ContextualInference::Commit) && emit_diagnostics,
                );
                if !self.builder.validate_generic_class_attribute_access(
                    self.target,
                    object_ty,
                    emit_diagnostics,
                ) {
                    return false;
                }
                if !self.final_assignment_is_valid(object_ty, *qualifiers, emit_diagnostics) {
                    return false;
                }
                let valid = self.check_type_pair(value_ty, *ty, emit_diagnostics);
                if *possibly_missing {
                    self.report(AssignmentAttributeWriteDiagnostic::PossiblyMissing);
                }
                valid
            }
            FallbackAttributeWriteRequirement::PossiblyMissing => {
                self.report(AssignmentAttributeWriteDiagnostic::PossiblyMissing);
                true
            }
        }
    }

    fn report(&mut self, diagnostic: AssignmentAttributeWriteDiagnostic<'db>) {
        let db = self.builder.db();
        let env = self.builder.program_environment();
        match diagnostic {
            AssignmentAttributeWriteDiagnostic::InvalidCompositeAssignment {
                object_ty,
                value_ty,
            } => {
                if let Some(builder) = self
                    .builder
                    .context
                    .report_lint(&INVALID_ASSIGNMENT, self.target)
                {
                    let settings = DisplaySettings::from_possibly_ambiguous_types(
                        db,
                        env,
                        [value_ty, object_ty],
                    );
                    builder.into_diagnostic(format_args!(
                        "Object of type `{}` is not assignable to attribute `{}` on type `{}`",
                        value_ty.display_with(db, env, settings.clone()),
                        self.attribute,
                        object_ty.display_with(db, env, settings),
                    ));
                }
            }
            AssignmentAttributeWriteDiagnostic::DifferentAnonNamedTuples { object_ty } => {
                if let Some(builder) = self
                    .builder
                    .context
                    .report_lint(&INVALID_ASSIGNMENT, self.target)
                {
                    let mut diagnostic = builder.into_diagnostic(format_args!(
                        "The members of `{}` would build different anonymous named tuples \
                         from this value for attribute `{}`",
                        object_ty.display(db, env),
                        self.attribute,
                    ));
                    diagnostic.info(
                        "a plain tuple literal is built as the anonymous named tuple its \
                         declaration expects, and one value reaches whichever member the \
                         receiver is",
                    );
                }
            }
            AssignmentAttributeWriteDiagnostic::CannotAssign => {
                if let Some(builder) = self
                    .builder
                    .context
                    .report_lint(&INVALID_ASSIGNMENT, self.target)
                {
                    builder.into_diagnostic(format_args!(
                        "Cannot assign to attribute `{}` on type `{}`",
                        self.attribute,
                        self.object_ty.display(db, env),
                    ));
                }
            }
            AssignmentAttributeWriteDiagnostic::CannotAssignToClassVar => {
                if let Some(builder) = self
                    .builder
                    .context
                    .report_lint(&INVALID_ATTRIBUTE_ACCESS, self.target)
                {
                    builder.into_diagnostic(format_args!(
                        "Cannot assign to ClassVar `{}` from an instance of type `{}`",
                        self.attribute,
                        self.object_ty.display(db, env),
                    ));
                }
            }
            AssignmentAttributeWriteDiagnostic::TerminalSetAttr {
                member_exists,
                is_read_only,
            } => {
                if let Some(builder) = self
                    .builder
                    .context
                    .report_lint(&INVALID_ASSIGNMENT, self.target)
                {
                    let message = if !member_exists {
                        format!(
                            "Cannot assign to unresolved attribute `{}` on type `{}`",
                            self.attribute,
                            self.object_ty.display(db, env)
                        )
                    } else if is_read_only {
                        format!(
                            "Property `{}` defined in `{}` is read-only",
                            self.attribute,
                            self.object_ty.display(db, env)
                        )
                    } else {
                        format!(
                            "Cannot assign to attribute `{}` on type `{}` whose `__setattr__` method returns `Never`/`NoReturn`",
                            self.attribute,
                            self.object_ty.display(db, env)
                        )
                    };
                    builder.into_diagnostic(message);
                }
            }
            AssignmentAttributeWriteDiagnostic::TerminalDescriptor => {
                if let Some(builder) = self
                    .builder
                    .context
                    .report_lint(&INVALID_ASSIGNMENT, self.target)
                {
                    builder.into_diagnostic(format_args!(
                        "Cannot assign to attribute `{}` on type `{}` whose `__set__` method returns `Never`/`NoReturn`",
                        self.attribute,
                        self.object_ty.display(db, env),
                    ));
                }
            }
            AssignmentAttributeWriteDiagnostic::BadDunderSet {
                failure,
                descriptor_ty,
            } => {
                report_bad_dunder_set_call(
                    &self.builder.context,
                    &failure,
                    self.object_ty,
                    descriptor_ty,
                    self.target,
                    self.value,
                );
            }
            AssignmentAttributeWriteDiagnostic::PossiblyMissing => {
                report_possibly_missing_attribute(
                    &self.builder.context,
                    self.target,
                    self.attribute,
                    self.object_ty,
                );
            }
            AssignmentAttributeWriteDiagnostic::BadSetAttr { value_ty, failure } => {
                failure.report_diagnostics_with_override(
                    &self.builder.context,
                    self.target.into(),
                    &CallDiagnosticOverride {
                        lint: &INVALID_ASSIGNMENT,
                        message: format!(
                            "Cannot assign object of type `{}` to attribute `{}` on type `{}`",
                            value_ty.display(db, env),
                            self.attribute,
                            self.object_ty.display(db, env)
                        ),
                        info: "This assignment implicitly calls a custom `__setattr__` method",
                        argument_ranges: &[self.target.range(), self.value.range()],
                    },
                );
            }
            AssignmentAttributeWriteDiagnostic::Unresolved { with_period: false }
                if self
                    .object_ty
                    .nominal_class(db, env)
                    .and_then(|class| class.static_class_literal(db))
                    .is_some_and(|class| class.lacks_instance_storage(db, self.attribute))
                    && !self
                        .object_ty
                        .class_member(db, env, self.attribute)
                        .place
                        .is_undefined() =>
            {
                if let Some(builder) = self.builder.context.report_lint(&MISSING_SLOT, self.target)
                {
                    let mut diagnostic = builder.into_diagnostic(format_args!(
                        "Cannot assign to attribute `{}`: `{}` has no slot or instance dictionary",
                        self.attribute,
                        self.object_ty.display(db, env),
                    ));
                    diagnostic.info(format_args!(
                        "Attribute `{}` is declared but is not included in `__slots__`",
                        self.attribute,
                    ));
                }
            }
            AssignmentAttributeWriteDiagnostic::Unresolved { with_period } => {
                if let Some(builder) = self
                    .builder
                    .context
                    .report_lint(&MISSING_ATTRIBUTE, self.target)
                {
                    if with_period {
                        builder.into_diagnostic(format_args!(
                            "Unresolved attribute `{}` on type `{}`.",
                            self.attribute,
                            self.object_ty.display(db, env)
                        ));
                    } else {
                        builder.into_diagnostic(format_args!(
                            "Unresolved attribute `{}` on type `{}`",
                            self.attribute,
                            self.object_ty.display(db, env)
                        ));
                    }
                }
            }
            AssignmentAttributeWriteDiagnostic::CannotAssignToInstanceAttribute => {
                if let Some(builder) = self
                    .builder
                    .context
                    .report_lint(&INVALID_ATTRIBUTE_ACCESS, self.target)
                {
                    builder.into_diagnostic(format_args!(
                        "Cannot assign to instance attribute `{}` from the class object `{}`",
                        self.attribute,
                        self.object_ty.display(db, env)
                    ));
                }
            }
        }
    }
}
