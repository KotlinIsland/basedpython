use compact_str::CompactString;
use itertools::{Either, Itertools};
use ruff_db::diagnostic::{Annotation, Diagnostic, SubDiagnostic, SubDiagnosticSeverity};
use ruff_db::source::source_text;
use ruff_diagnostics::{Edit, Fix};
use ruff_python_ast::helpers::{
    ParameterField, TypeModifier, UseSiteVariance, is_dotted_name, is_top_parameters,
    is_top_star_marker, top_star_marker_ranges_in_slice, type_modifier_marker,
    use_site_variance_marker,
};
use ruff_python_ast::name::{Name, UnqualifiedName};
use ruff_python_ast::token::{Token, TokenKind, parenthesized_range};
use ruff_python_ast::{self as ast, CallableParameterModifiers, PythonVersion};
use ruff_source_file::LineRanges;
use ruff_text_size::{Ranged, TextRange};

use super::{DeferredExpressionState, InferenceRegion, TypeHoles, TypeInferenceBuilder};
use crate::types::ClassType;
use crate::types::call::{CallArguments, CallError};
use crate::types::dedicated::django;
use crate::types::deferred::{
    CallTypeArgument, call_operation, call_type_arguments, is_symbolic_operand,
};
use crate::types::diagnostic::{
    self, CYCLIC_TYPE_ALIAS_DEFINITION, EXPERIMENTAL_SYNTAX, INVALID_INIT_TYPE_VARIABLE,
    INVALID_PARAMSPEC, INVALID_TYPE_FORM, MISSING_ATTRIBUTE, NOT_SUBSCRIPTABLE,
    UNBOUND_TYPE_VARIABLE, UNSUPPORTED_OPERATOR, report_invalid_argument_number_to_special_form,
    report_invalid_arguments_to_callable, report_invalid_concatenate_last_arg,
    report_invalid_repeated_underscore, report_missing_type_arguments,
    report_unsupported_binary_operation,
};
use crate::types::exceptions::check_callable_raises_clause;
use crate::types::function::{FunctionDecorators, FunctionType};
use crate::types::generics::callable_type_binding_context;
use crate::types::gradual::GradualReading;
use crate::types::infer::builder::TypeParamReification;
use crate::types::infer::builder::binary_expressions::BinaryInferenceState;
use crate::types::infer::infer_scope_types;
use crate::types::infer::legacy_type_alias::{
    TypeExpressionAssignment, non_alias_assignment, type_expression_assignment,
};
use crate::types::infer::{
    CyclicTypeAliasError, InferenceFlags, LegacyTypeAliasInference, TypeExpressionFlags,
    infer_legacy_type_alias, legacy_type_alias_parameters, non_alias_type_expression_diagnostics,
};
use crate::types::int_range::IntInterval;
use crate::types::match_type::type_alias_application;
use crate::types::repeated_underscore::{
    LoweredParameters, ParameterSlot, WrittenNames, callable_parameter_slots,
    lower_repeated_underscores,
};
use crate::types::signatures::{
    CallableSignature, ConcatenateTail, NarrowingGuard, NarrowingGuardKind, ParameterKind,
    Signature, SignatureRaises,
};
use crate::types::special_form::{AliasSpec, LegacyStdlibAlias};
use crate::types::string_annotation::parse_string_annotation;
use crate::types::template::{
    Promotable, TemplateLiteralType, TemplatePart, Written, WrittenType, finite_string_set,
    is_symbolic_type_operation,
};
use crate::types::tuple::{TupleSpec, TupleSpecBuilder, TupleType};
use crate::types::type_arguments::{
    lacks_a_default, leaves_type_arguments_out, top_of_left_out_arguments,
};
use crate::types::type_fn::{
    TypeArgumentsError, TypeFnArguments, TypeFnOutcome, bind_type_arguments, evaluate_type_fn,
    not_evaluated, unevaluated_type,
};
use ty_python_core::definition::{Definition, DefinitionKind};
use ty_python_core::scope::{NodeWithScopeRef, ScopeKind};

use crate::types::ProgramEnvironment;
use crate::types::{
    BindingContext, BoundTypeVarInstance, CallableType, DeferredOperation, DeferredType,
    DynamicType, GenericContext, IntersectionBuilder, IntersectionType, InvalidTypeExpression,
    KnownClass, KnownInstanceType, LintDiagnosticGuard, LiteralValueTypeKind, OverlappingType,
    ParamSpecAttrKind, Parameter, Parameters, RestrictedType, SpecialFormType, SubclassOfType,
    Type, TypeCheckDiagnostics, TypeContext, TypeFormType, TypeGuardType, TypeIsType, TypeMapping,
    TypeVarKind, UnionBuilder, UnionType, UnsafeUnionType, any_over_type, binding_type,
    specialized_class_instance, todo_type,
};
use crate::{
    DisplaySettings, FxOrderSet, SemanticModel, add_inferred_python_version_hint_to_diagnostic,
};

/// The type an annotation denotes and, when valid in the enclosing `|`'s context, its runtime value.
/// For example, `bool | int` denotes `int` but evaluates to a union object.
struct InferredUnionOperand<'db> {
    annotation: Type<'db>,
    runtime_value: Option<Type<'db>>,
}

enum LegacyTypeAliasReference<'db> {
    Alias(Type<'db>, Option<GenericContext<'db>>),
    /// The definition is invalid as a type alias, and its use has been rejected.
    Invalid,
    /// Use ordinary value-to-type conversion, including recovery for invalid type arguments.
    ValueFallback,
}

/// Type expressions
impl<'db> TypeInferenceBuilder<'db, '_> {
    fn legacy_type_alias_reference(
        &mut self,
        value_ty: Type<'db>,
        assignment: Option<TypeExpressionAssignment<'db>>,
        reference: &ast::Expr,
    ) -> LegacyTypeAliasReference<'db> {
        let db = self.db();
        let Some(alias_definition) = assignment.and_then(|assignment| assignment.alias) else {
            return LegacyTypeAliasReference::ValueFallback;
        };
        let definition = alias_definition.definition;
        let parameters = legacy_type_alias_parameters(db, definition);
        let inference = infer_legacy_type_alias(db, definition, parameters);
        // Preserve cycle errors even when recovery removes every recursive reference. Both
        // runtime-value inference and enclosing aliases need the fallback type to converge.
        let ty = inference.ty.unwrap_or_else(|error| error.fallback_type);

        // An ordinary assignment whose value is not a valid type expression remains a
        // variable. Keep recursive recovery types, which can preserve useful structure even
        // when part of an alias is invalid, and validate PEP 613 aliases at their definitions.
        if alias_definition.is_implicit
            && inference.ty.is_ok()
            && inference.context.has_invalid_type_form
            && !any_over_type(db, self.program_environment(), ty, false, |ty| {
                matches!(ty, Type::Recursive(_))
            })
        {
            // Reject an invalid definition before converting its runtime value to a type.
            // For example, `Number = 1 + 2` is invalid because of its right-hand side,
            // independently of the resulting `Literal[3]` value. Generic subscriptions with
            // invalid arguments, such as `list[1]`, can still recover as `list[Unknown]`.
            return if self.reject_non_alias_reference(value_ty, Some(definition), reference) {
                LegacyTypeAliasReference::Invalid
            } else {
                LegacyTypeAliasReference::ValueFallback
            };
        }
        if inference.context.has_invalid_type_form {
            self.context.mark_invalid_type_form();
        }

        // Diagnostics and suppression usage belong to the file defining the alias.
        if definition.program_file(db) == self.program_file()
            && self.context.should_collect_diagnostics()
        {
            self.legacy_aliases.insert(definition);
        }
        LegacyTypeAliasReference::Alias(ty, parameters)
    }

    /// Infer the value type and optional source definition for an assignment such as
    /// `Forwarded = Items` or `Forwarded = module.Items`. The caller uses the definition to
    /// preserve the referenced alias's type parameters.
    ///
    /// `legacy_type_alias_definition` first tries `forwarding_alias_definition`. For a simple name,
    /// that lookup follows bindings without inferring their values, avoiding recursive alias
    /// cycles. When it cannot identify an alias, this method uses normal expression inference
    /// to account for conditional bindings, fallback scopes, and locally narrowed attributes.
    ///
    /// The returned type describes the referenced value, without conversion to the type it denotes
    /// or default specialization. Diagnostics are reported by ordinary assignment checking.
    pub(in crate::types::infer) fn finish_implicit_alias_reference(
        mut self,
        definition: Definition<'db>,
        value: &ast::Expr,
    ) -> (Type<'db>, Option<Definition<'db>>) {
        self.typevar_binding_context = Some(definition);
        self.context.inference_flags |=
            InferenceFlags::IN_TYPE_ALIAS | InferenceFlags::IN_TYPE_EXPRESSION;
        self.context.suppress_diagnostics();
        if self.in_stub() {
            self.replace_deferred_state(DeferredExpressionState::Deferred);
        }
        let reference = self.infer_type_expression_reference(value);
        self.context.defuse();
        reference
    }

    /// Infer an ordinary assignment's right-hand side as a type expression to explain
    /// why its value cannot be used as a type.
    ///
    /// For example, `Number = type(1)` is valid at runtime, but using `Number` as a type
    /// is invalid because the right-hand side is a call. The caller attaches the returned
    /// `invalid-type-form` diagnostics as subdiagnostics at that reference. Collect them
    /// even when the defining file is unchecked or suppresses diagnostics.
    pub(in crate::types::infer) fn finish_non_alias_type_expression_diagnostics(
        mut self,
        definition: Definition<'db>,
        value: &ast::Expr,
    ) -> TypeCheckDiagnostics {
        self.context.collect_type_expression_diagnostics();
        self.finish_legacy_type_alias(definition, value)
            .context
            .diagnostics
    }

    pub(in crate::types::infer) fn finish_legacy_type_alias(
        mut self,
        definition: Definition<'db>,
        value: &ast::Expr,
    ) -> LegacyTypeAliasInference<'db> {
        self.typevar_binding_context = Some(definition);
        self.context.inference_flags |= InferenceFlags::IN_TYPE_ALIAS;
        let ty = self.infer_type_expression(value);
        let db = self.db();
        // django-stubs' placeholder for the user model, which the settings decide
        let ty = match definition.kind(db) {
            DefinitionKind::AnnotatedAssignment(assignment) => {
                let env = self.program_environment();
                django::user_model_placeholder(
                    db,
                    env,
                    definition,
                    assignment.target(self.module()),
                )
                .map_or(ty, |model| {
                    Type::instance(db, env, model.default_specialization(db))
                })
            }
            _ => ty,
        };
        let ty = if ty.has_unguarded_alias_cycle(db) {
            let target = match definition.kind(db) {
                DefinitionKind::Assignment(assignment) => Some(assignment.target(self.module())),
                DefinitionKind::AnnotatedAssignment(assignment) => {
                    Some(assignment.target(self.module()))
                }
                _ => None,
            };
            if let Some(name) = target.and_then(ast::Expr::as_name_expr)
                && let Some(diagnostic) = self
                    .context
                    .report_lint(&CYCLIC_TYPE_ALIAS_DEFINITION, value)
            {
                diagnostic.into_diagnostic(format_args!(
                    "Type alias `{}` has a circular definition",
                    name.id
                ));
            }
            Err(CyclicTypeAliasError { fallback_type: ty })
        } else {
            Ok(ty)
        };
        LegacyTypeAliasInference {
            ty,
            context: self.context.finish(),
            legacy_aliases: self.legacy_aliases.into_iter().collect(),
        }
    }

    const fn type_expression_context(&self) -> &'static str {
        self.inference_flags().type_expression_context()
    }

    /// Infer the type of a type expression.
    pub(super) fn infer_type_expression(&mut self, expression: &ast::Expr) -> Type<'db> {
        if let Some(ty) = self.infer_value_read_as_type(expression) {
            return ty;
        }
        let ty = self.infer_type_expression_unstored(expression);
        self.store_expression_type(expression, ty);
        ty
    }

    /// Infer the type of a type expression in type-expression context, without recording the
    /// result against `expression`.
    ///
    /// A caller that stores a *different* type against the expression than the one the type
    /// expression denotes needs this, because `store_expression_type` accepts one entry per
    /// node.
    pub(super) fn infer_type_expression_unstored(&mut self, expression: &ast::Expr) -> Type<'db> {
        self.with_type_expression_context(|builder| {
            builder.infer_type_expression_no_store(expression)
        })
    }

    fn with_type_expression_context<R>(&mut self, infer: impl FnOnce(&mut Self) -> R) -> R {
        let previous_deferred_state = self.deferred_state;
        let was_in_type_expression = self
            .inference_flags()
            .contains(InferenceFlags::IN_TYPE_EXPRESSION);
        let was_in_nested_type_expression = self
            .inference_flags()
            .contains(InferenceFlags::IN_NESTED_TYPE_EXPRESSION);
        let previously_in_nested_type_expression = self.context.inference_flags.replace(
            InferenceFlags::IN_NESTED_TYPE_EXPRESSION,
            was_in_type_expression || was_in_nested_type_expression,
        );
        let previously_in_type_expression = self
            .context
            .inference_flags
            .replace(InferenceFlags::IN_TYPE_EXPRESSION, true);

        // Annotation expressions are always deferred in stub files.
        if self.in_stub() {
            self.replace_deferred_state(DeferredExpressionState::Deferred);
        }

        let result = infer(self);
        self.deferred_state = previous_deferred_state;
        self.context.inference_flags.set(
            InferenceFlags::IN_NESTED_TYPE_EXPRESSION,
            previously_in_nested_type_expression,
        );
        self.context.inference_flags.set(
            InferenceFlags::IN_TYPE_EXPRESSION,
            previously_in_type_expression,
        );
        result
    }

    /// Similar to [`infer_type_expression`], but accepts a [`DeferredExpressionState`].
    ///
    /// [`infer_type_expression`]: TypeInferenceBuilder::infer_type_expression
    pub(super) fn infer_type_expression_with_state(
        &mut self,
        expression: &ast::Expr,
        deferred_state: DeferredExpressionState,
    ) -> Type<'db> {
        let previous_deferred_state = self.replace_deferred_state(deferred_state);
        let annotation_ty = self.infer_type_expression(expression);
        self.deferred_state = previous_deferred_state;
        annotation_ty
    }

    fn report_invalid_type_expression(
        &self,
        expression: impl Ranged,
        message: impl std::fmt::Display,
    ) -> Option<LintDiagnosticGuard<'_, '_>> {
        self.context
            .report_lint(&INVALID_TYPE_FORM, expression)
            .map(|builder| {
                diagnostic::add_type_expression_reference_link(builder.into_diagnostic(message))
            })
    }

    /// basedpython: a *call type* — `Fn(A, B)` is the type calling a value of type `Fn` with
    /// values of types `A` and `B` returns. The callee and the arguments are type expressions,
    /// so each stands for a value of the type it names, the view a body has of its parameters.
    ///
    /// The call is checked against the callee's bound, as the same call in a body is, and a
    /// call the bound does not admit is reported here. A callee that is still a type parameter
    /// keeps the call symbolic, so that it is made again with whatever a specialization
    /// substitutes; any other callee answers it now, as the same call in a body does
    fn infer_call_type_expression(&mut self, call_expr: &ast::ExprCall) -> Type<'db> {
        let db = self.db();
        let env = self.program_environment();
        let callee = self.infer_type_expression(&call_expr.func);
        let arguments = self.infer_call_type_arguments(&call_expr.arguments);
        let (kinds, types): (Vec<_>, Vec<_>) = arguments.iter().cloned().unzip();
        let mut results = Vec::new();
        for call_arguments in &call_type_arguments(db, env, &kinds, &types) {
            match callee.try_call(db, env, call_arguments) {
                Ok(bindings) => results.push(bindings.return_type(db, env)),
                Err(CallError(_, bindings)) => {
                    bindings.report_diagnostics(&self.context, call_expr.into());
                    return Type::unknown();
                }
            }
        }
        let return_type = UnionType::from_elements(db, env, results);
        if !is_symbolic_operand(callee)
            || callee
                .as_typevar()
                .is_some_and(|typevar| typevar.typevar(db).is_self(db))
        {
            return return_type;
        }
        let (operation, operands) = call_operation(callee, arguments);
        DeferredType::build(db, env, &operation, operands)
    }

    /// basedpython: the arguments of a call type, in the order they are written.
    fn infer_call_type_arguments(
        &mut self,
        arguments: &ast::Arguments,
    ) -> Vec<(CallTypeArgument, Type<'db>)> {
        let db = self.db();
        let env = self.program_environment();
        arguments
            .iter_source_order()
            .map(|argument| match argument {
                ast::ArgOrKeyword::Arg(value @ ast::Expr::Starred(_)) => {
                    let unpacked = match self.infer_type_expression(value) {
                        Type::TypeVar(typevar) if typevar.is_typevartuple(db) => {
                            Type::tuple(TupleType::unpacked_typevartuple(db, env, typevar))
                        }
                        unpacked => unpacked,
                    };
                    (CallTypeArgument::Variadic, unpacked)
                }
                ast::ArgOrKeyword::Arg(value) => (
                    CallTypeArgument::Positional,
                    self.infer_type_expression(value),
                ),
                ast::ArgOrKeyword::Keyword(ast::Keyword {
                    arg: Some(name),
                    value,
                    ..
                }) => (
                    CallTypeArgument::Keyword(name.id.clone()),
                    self.infer_type_expression(value),
                ),
                ast::ArgOrKeyword::Keyword(ast::Keyword { value, .. }) => {
                    // the pack is named bare after the stars, as it is in `(**P) -> R`
                    let previously_allowed_paramspec = self
                        .context
                        .inference_flags
                        .replace(InferenceFlags::ALLOW_PARAMSPEC_TYPE_EXPR, true);
                    let unpacked = self.infer_type_expression(value);
                    self.context.inference_flags.set(
                        InferenceFlags::ALLOW_PARAMSPEC_TYPE_EXPR,
                        previously_allowed_paramspec,
                    );
                    let kind = if unpacked
                        .as_typevar()
                        .is_some_and(|typevar| typevar.is_parameter_pack(db))
                    {
                        CallTypeArgument::Parameters
                    } else {
                        CallTypeArgument::Keywords
                    };
                    (kind, unpacked)
                }
            })
            .collect()
    }

    /// basedpython: an [attribute type](crate::types::deferred) whose receiver is
    /// itself a type expression — `X[A].x` is the type of `X`'s member `x` when `T`
    /// is `A`. The receiver is resolved as a type rather than as a value, so the
    /// lookup runs against an instance of it, exactly as it does for the bare
    /// type-parameter form.
    ///
    /// A receiver that still mentions a type parameter (`X[T].x`) keeps the whole
    /// thing symbolic; a ground one folds here and now.
    fn infer_attribute_type_expression(&mut self, attribute: &ast::ExprAttribute) -> Type<'db> {
        let env = self.program_environment();
        let receiver = self.infer_type_expression(&attribute.value);
        let db = self.db();
        let member = &attribute.attr.id;
        if receiver.member(db, env, member).place.is_undefined() {
            if let Some(builder) = self.context.report_lint(&MISSING_ATTRIBUTE, attribute) {
                builder.into_diagnostic(format_args!(
                    "Object of type `{}` has no attribute `{member}`",
                    receiver.display(db, env),
                ));
            }
            return Type::unknown();
        }
        DeferredType::build(
            db,
            env,
            &DeferredOperation::Attribute(member.clone()),
            Box::from([receiver]),
        )
    }

    /// Infer a dotted name that *is* a type expression, as opposed to one reached
    /// through a type expression's nested value inference. Only here does basedpython
    /// read `T.a` as an [attribute type](crate::types::deferred).
    pub(super) fn infer_dotted_type_expression_reference(
        &mut self,
        expression: &ast::Expr,
    ) -> (Type<'db>, Option<Definition<'db>>) {
        let previously_resolving = self
            .context
            .inference_flags
            .replace(InferenceFlags::RESOLVING_DOTTED_TYPE_EXPRESSION, true);
        let reference = self.infer_type_expression_reference(expression);
        self.context.inference_flags.set(
            InferenceFlags::RESOLVING_DOTTED_TYPE_EXPRESSION,
            previously_resolving,
        );
        reference
    }

    /// Resolve a type-expression reference once, retaining its source definition.
    pub(super) fn infer_type_expression_reference(
        &mut self,
        expression: &ast::Expr,
    ) -> (Type<'db>, Option<Definition<'db>>) {
        match expression {
            ast::Expr::Name(name) if name.ctx.is_load() => {
                self.infer_name_expression_load(name, TypeContext::default())
            }
            ast::Expr::Attribute(attribute) if attribute.ctx.is_load() => {
                let resolved = self.infer_attribute_expression_load(attribute);
                (resolved.inner_type(), resolved.provenance().definition())
            }
            _ => (
                self.infer_expression(expression, TypeContext::default()),
                None,
            ),
        }
    }

    pub(super) fn infer_name_or_attribute_type_expression(
        &mut self,
        ty: Type<'db>,
        definition: Option<Definition<'db>>,
        annotation: &ast::Expr,
    ) -> Type<'db> {
        let db = self.db();
        let env = self.program_environment();
        let assignment =
            definition.and_then(|definition| type_expression_assignment(db, definition));
        match self.legacy_type_alias_reference(ty, assignment, annotation) {
            LegacyTypeAliasReference::Alias(alias, parameters) => {
                let specialization =
                    parameters.map(|params| params.default_specialization(db, None));
                let mut ty = alias.apply_optional_specialization(db, specialization);
                if self.gradual_reading().is_explicit()
                    && !self.in_class_object_type
                    && parameters.is_some_and(|parameters| lacks_a_default(db, parameters))
                {
                    ty = ty.top_materialization(db, env);
                    self.store_type_expression_flags(annotation, TypeExpressionFlags::BARE_GENERIC);
                }
                return self.check_type_variable_scope(annotation, ty);
            }
            LegacyTypeAliasReference::Invalid => return Type::unknown(),
            LegacyTypeAliasReference::ValueFallback => {}
        }
        // a dotted name whose lookup already produced a type names that type directly;
        // there is no value whose type-expression meaning still has to be taken. that
        // covers `P.args` / `P.kwargs` and basedpython's `T.a` attribute types
        if annotation.is_attribute_expr()
            && match ty {
                Type::TypeVar(tvar) => tvar.paramspec_attr(self.db()).is_some(),
                Type::Deferred(deferred) => deferred.is_attribute(self.db()),
                _ => false,
            }
        {
            if let Type::TypeVar(tvar) = ty
                && let Some(attr) = tvar.paramspec_attr(self.db())
            {
                self.report_paramspec_attribute_spelling(annotation, tvar, attr);
            }
            return ty;
        }
        // basedpython: a bare enum member (`E.A`) in type position denotes its
        // enum-literal type — `a: E.A` is `a: Literal[E.A]`
        if self.is_basedpython_file()
            && let Type::LiteralValue(literal) = ty
            && literal.is_enum()
        {
            return Type::LiteralValue(literal.to_unpromotable());
        }
        let result = ty.default_specialize(db, env).in_type_expression(
            db,
            self.scope(),
            self.typevar_binding_context,
            self.inference_flags(),
        );
        let definition = assignment.map(|assignment| assignment.definition);
        // Do not add alias diagnostics when value-to-type conversion is still incomplete.
        if result.as_ref().is_ok_and(|result| !result.is_todo())
            && self.reject_non_alias_reference(ty, definition, annotation)
        {
            return Type::unknown();
        }
        // a type test's target is complete without type arguments: it asks
        // whether the value is one of these, and the arguments are what the
        // runtime cannot see either way. that holds for the target itself, not
        // for a bare generic *inside* it — `x is A[list]` really does leave an
        // argument the probe compares
        let bare_target_is_complete = self
            .inference_flags()
            .contains(InferenceFlags::IN_TYPE_TEST_TARGET)
            && !self
                .inference_flags()
                .contains(InferenceFlags::IN_NESTED_TYPE_EXPRESSION);
        if self.gradual_reading().is_explicit() {
            if !self.in_class_object_type
                && leaves_type_arguments_out(db, ty)
                && let Ok(bare) = &result
                // `x is Callable` asks what `callable(x)` does, which is no question about the
                // parameters
                && !(bare_target_is_complete && bare.class_specialization(db, env).is_none())
            {
                let top = top_of_left_out_arguments(db, env, *bare)
                    .unwrap_or_else(|| bare.top_materialization(db, env));
                self.store_type_expression_flags(annotation, TypeExpressionFlags::BARE_GENERIC);
                return top;
            }
        } else if !bare_target_is_complete {
            if !self.in_class_object_type && leaves_type_arguments_out(db, ty) {
                self.store_type_expression_flags(annotation, TypeExpressionFlags::BARE_GENERIC);
            }
            report_missing_type_arguments(&self.context, ty, annotation);
        }
        let result_ty = result.unwrap_or_else(|error| {
            let causes = self.find_non_alias_diagnostics(ty, definition);
            for invalid in error.invalid_expressions {
                if matches!(invalid, InvalidTypeExpression::InvalidBareTypeVarTuple(_)) {
                    self.store_type_expression_flags(
                        annotation,
                        TypeExpressionFlags::INVALID_BARE_TYPE_VAR_TUPLE,
                    );
                }
                let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, annotation) else {
                    continue;
                };
                let flags = self.inference_flags();
                let reason = invalid.reason(db, env, flags);
                let diagnostic = if let Some(causes) = causes {
                    let mut diagnostic = builder
                        .with_message_override(
                            Self::invalid_variable_type_expression_message(annotation),
                            &Self::invalid_type_alias_message(annotation),
                        )
                        .into_diagnostic(reason);
                    Self::add_non_alias_diagnostics(&mut diagnostic, causes);
                    diagnostic::add_type_expression_reference_link(diagnostic)
                } else {
                    builder.into_diagnostic(reason)
                };
                invalid.add_subdiagnostics(db, env, flags, diagnostic, annotation);
            }
            error.fallback_type
        });
        self.check_type_variable_scope(annotation, result_ty)
    }

    /// basedpython: a `ParamSpec`'s two halves are unpacked with stars — `*args: *P` and
    /// `**kwargs: **P` — the same way every other pack is. `P.args` / `P.kwargs` names an
    /// attribute of the type variable, which is not a thing a type expression can mean; it is
    /// the python spelling and stays confined to `.py` files.
    fn report_paramspec_attribute_spelling(
        &self,
        annotation: &ast::Expr,
        typevar: BoundTypeVarInstance<'db>,
        attr: ParamSpecAttrKind,
    ) {
        if !self.is_basedpython_file() {
            return;
        }
        let name = typevar.name(self.db());
        // a keyword-variadic pack has only the keyword half, so there is no positional
        // spelling to point at
        let suggestion = match attr {
            ParamSpecAttrKind::Args if typevar.is_keyword_variadic(self.db()) => None,
            ParamSpecAttrKind::Args => Some(format!("*{name}")),
            ParamSpecAttrKind::Kwargs => Some(format!("**{name}")),
        };
        if let Some(builder) = self.context.report_lint(&INVALID_PARAMSPEC, annotation) {
            let mut diagnostic = builder.into_diagnostic(format_args!(
                "`{name}.{attr}` is the python spelling of a parameter pack's \
                 {attr} and is not valid in a `.by` file",
            ));
            if let Some(suggestion) = suggestion {
                diagnostic
                    .set_primary_annotation_message(format_args!("Did you mean `{suggestion}`?"));
            } else {
                diagnostic.set_primary_annotation_message(format_args!(
                    "Keyword-variadic pack `{name}` has no positional parameters"
                ));
            }
        }
    }

    /// basedpython: if `ty` is `ty_extensions.Top` / `Bottom` and we are inside
    /// a subscript slice, record the materialization on the enclosing subscript
    /// and contribute `Any` / `Never` to the inner type. caller should return
    /// the result instead of going through the standard error path
    fn intercept_nested_top_bottom(&mut self, ty: Type<'db>) -> Option<Type<'db>> {
        if !self.is_basedpython_file()
            || !self
                .inference_flags()
                .contains(InferenceFlags::IN_SUBSCRIPT_SLICE)
        {
            return None;
        }
        let Type::SpecialForm(sf) = ty else {
            return None;
        };
        match sf {
            crate::types::SpecialFormType::Top => {
                self.slice_materialization = Some(crate::types::MaterializationKind::Top);
                Some(Type::any())
            }
            crate::types::SpecialFormType::Bottom => {
                self.slice_materialization = Some(crate::types::MaterializationKind::Bottom);
                Some(Type::Never)
            }
            _ => None,
        }
    }

    /// A PEP 604 union, `A | B | C`.
    ///
    /// `A | B | C` parses as `(A | B) | C`, so a long union is a chain of `|` nested to the left.
    /// Walking it by recursion costs a frame of [`Self::infer_type_expression_no_store`] for every
    /// member, and a union of a few dozen literals (`dbm`'s `_TFlags`) overflows a two-megabyte
    /// stack in an unoptimised build. So the chain is walked in a loop instead: its innermost
    /// left operand first, then each `|` outwards, which infers and checks every operand in the
    /// order the recursion did.
    ///
    /// Where the annotation is evaluated at runtime (`check_runtime`), each `|` is also checked
    /// against the runtime values of its operands, reusing the value an operand's own inference
    /// produced, and the value a nested `|` evaluates to is what the next one out checks.
    fn infer_union_type_expression(
        &mut self,
        outermost: &ast::ExprBinOp,
        check_runtime: bool,
    ) -> Type<'db> {
        self.infer_union_chain(outermost, check_runtime, false)
            .annotation
    }

    /// The `|` chain [`Self::infer_union_type_expression`] walks. `need_runtime_value` asks for
    /// the value the whole chain evaluates to as well, for an enclosing `|` to reuse.
    fn infer_union_chain(
        &mut self,
        outermost: &ast::ExprBinOp,
        check_runtime: bool,
        need_runtime_value: bool,
    ) -> InferredUnionOperand<'db> {
        let db = self.db();
        let env = self.program_environment();

        // every `|` of the chain, outermost first, with the expression a nested one is stored
        // against. the outermost is stored by whoever asked for it
        let mut chain: Vec<(Option<&ast::Expr>, &ast::ExprBinOp)> = vec![(None, outermost)];
        let mut innermost = outermost;
        while let ast::Expr::BinOp(nested) = &*innermost.left
            && nested.op == ast::Operator::BitOr
        {
            chain.push((Some(&*innermost.left), nested));
            innermost = nested;
        }

        let mut left = self.infer_union_operand(&innermost.left, check_runtime);
        for (expression, binary) in chain.into_iter().rev() {
            let right = self.infer_union_operand(&binary.right, check_runtime);
            let runtime_value = if check_runtime {
                // a nested `|` is the left operand of the next one out, which reuses its value
                self.check_union_operands(
                    binary,
                    &left,
                    &right,
                    expression.is_some() || need_runtime_value,
                )
            } else {
                None
            };
            let annotation = UnionType::from_two_elements_leave_aliases(
                db,
                env,
                left.annotation,
                right.annotation,
            );
            if let Some(expression) = expression {
                self.store_expression_type(expression, annotation);
            }
            left = InferredUnionOperand {
                annotation,
                runtime_value,
            };
        }
        left
    }

    fn infer_union_operand(
        &mut self,
        expr: &ast::Expr,
        check_runtime: bool,
    ) -> InferredUnionOperand<'db> {
        if check_runtime {
            self.infer_eager_union_operand(expr)
        } else {
            InferredUnionOperand {
                annotation: self.infer_type_expression(expr),
                runtime_value: None,
            }
        }
    }

    fn reject_non_alias_reference(
        &mut self,
        ty: Type<'db>,
        definition: Option<Definition<'db>>,
        reference: &ast::Expr,
    ) -> bool {
        // Unknown and provisional cycle types may come from incomplete inference or an error.
        if !ty.is_unknown()
            && !ty.is_divergent()
            && definition
                .is_some_and(|definition| non_alias_assignment(self.db(), definition, ty).is_some())
        {
            if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, reference) {
                let causes = self.find_non_alias_diagnostics(ty, definition);
                let mut diagnostic = builder
                    .into_diagnostic(Self::invalid_variable_type_expression_message(reference));
                if let Some(causes) = causes {
                    diagnostic.info(Self::invalid_type_alias_message(reference));
                    Self::add_non_alias_diagnostics(&mut diagnostic, causes);
                }
                diagnostic::add_type_expression_reference_link(diagnostic);
            }
            return true;
        }
        false
    }

    fn invalid_variable_type_expression_message(reference: &ast::Expr) -> String {
        UnqualifiedName::from_expr(reference).map_or_else(
            || "Variable cannot be used as a type".to_owned(),
            |name| format!("Variable `{name}` cannot be used as a type"),
        )
    }

    fn invalid_type_alias_message(reference: &ast::Expr) -> String {
        UnqualifiedName::from_expr(reference).map_or_else(
            || "This variable is not a valid type alias".to_owned(),
            |name| format!("`{name}` is not a valid type alias"),
        )
    }

    /// Find diagnostics explaining why the referenced assignment is not a valid type alias.
    fn find_non_alias_diagnostics(
        &self,
        ty: Type<'db>,
        definition: Option<Definition<'db>>,
    ) -> Option<&'db TypeCheckDiagnostics> {
        // Explain the original definition once, without recursively expanding errors from
        // other variables mentioned in its right-hand side.
        if self.context.is_type_expression_explanation()
            || !self.context.is_lint_enabled(&INVALID_TYPE_FORM)
        {
            return None;
        }
        let definition = non_alias_assignment(self.db(), definition?, ty)?;
        let causes = non_alias_type_expression_diagnostics(self.db(), definition);
        causes.has_reports().then_some(causes)
    }

    /// Attach the errors from the invalid definition as notes at the use site.
    fn add_non_alias_diagnostics(diagnostic: &mut Diagnostic, causes: &TypeCheckDiagnostics) {
        for cause in causes {
            let mut sub = SubDiagnostic::new(SubDiagnosticSeverity::Info, cause.headline_message());
            for annotation in cause.annotations() {
                sub.annotate(annotation.clone());
            }
            diagnostic.sub(sub);
        }
    }

    /// Can we replace a collection literal with a subscription like `list[int]`?
    fn can_fix_collection_literal(&self, expression: &ast::Expr, builtin: &str) -> bool {
        let db = self.db();
        // Alias explanations discard fixes, so skip loading tokens for the edit.
        !self.context.is_type_expression_explanation()
            && !self.in_string_annotation()
            && self.program_environment().python_version(db) >= PythonVersion::PY39
            && !source_text(db, self.file()).contains_line_break(expression.range())
            && SemanticModel::new(db, self.program_file())
                .definitely_has_builtin_binding(builtin, expression.into())
    }

    fn should_check_runtime_errors(&self, expression: impl Ranged) -> bool {
        !self.deferred_state.is_deferred()
            && !self.in_stub()
            && !self.is_in_type_checking_block(self.scope(), expression)
    }

    /// Infer the type of a type expression without storing the result.
    // a type nested deep recurses through here once a level, and this must not add a frame to
    // that where nothing inlines by itself
    #[expect(clippy::inline_always)]
    #[inline(always)]
    pub(super) fn infer_type_expression_no_store(&mut self, expression: &ast::Expr) -> Type<'db> {
        let ty = self.infer_type_expression_spelling(expression);
        if self.is_basedpython_file() {
            self.record_symbolic_type_operation(expression, ty);
        }
        // an expression that spells a literal wrote it as a type: `1` is `Literal[1]`. a form that
        // reads a value's type, `typeof x` where `x = 1`, says what the value's inference says
        if let Type::LiteralValue(literal) = ty
            && matches!(
                expression,
                ast::Expr::NumberLiteral(_)
                    | ast::Expr::StringLiteral(_)
                    | ast::Expr::BytesLiteral(_)
                    | ast::Expr::BooleanLiteral(_)
                    | ast::Expr::FString(_)
                    | ast::Expr::UnaryOp(_)
                    | ast::Expr::BinOp(_)
                    | ast::Expr::Call(_)
            )
        {
            return Type::LiteralValue(literal.to_unpromotable());
        }
        ty
    }

    /// basedpython: records `expression`, of type `ty`, when the transpiler writes it as the
    /// type it folds to ([`is_symbolic_type_operation`]), with that type's spelling. it folds
    /// none the checker resolved no type for, which leaves the operation to ty's own diagnostic
    fn record_symbolic_type_operation(&self, expression: &ast::Expr, ty: Type<'db>) {
        let db = self.db();
        if ty.is_dynamic() && !matches!(ty, Type::Dynamic(DynamicType::Any)) {
            return;
        }
        let is_operation = is_symbolic_type_operation(db, expression, |inner| {
            if std::ptr::eq(inner, expression) {
                Some(ty)
            } else {
                self.try_expression_type(inner)
            }
        });
        if !is_operation {
            return;
        }
        let Some(spelling) = ty.source_spelling_in(
            db,
            self.program_environment(),
            self.program_file(),
            DisplaySettings::default().with_reduced_symbolic_operations(),
        ) else {
            return;
        };
        self.context.record_written_type(WrittenType {
            range: expression.range(),
            written: Written::Fold(spelling.text.into_boxed_str()),
        });
    }

    fn infer_type_expression_spelling(&mut self, expression: &ast::Expr) -> Type<'db> {
        let db = self.db();
        let env = self.program_environment();
        let ignore_experimental_runtime_errors = |builder: &Self| {
            !builder.should_check_runtime_errors(expression)
                || matches!(builder.scope.scope(db).kind(), ScopeKind::TypeAlias)
        };

        // basedpython: a use-site type modifier (`literal T`, `final T`). The
        // parser encodes it as a marker subscript, so it has to be recognised
        // before the generic subscript arm reads it as a subscription
        if let Some((modifier, inner)) = type_modifier_marker(expression) {
            let inner_ty = self.infer_type_expression(inner);
            return RestrictedType::from_type_expression(self.db(), env, modifier, inner_ty);
        }

        // https://typing.python.org/en/latest/spec/annotations.html#grammar-token-expression-grammar-type_expression
        match expression {
            ast::Expr::Name(name) => match name.ctx {
                ast::ExprContext::Load if self.is_type_hole(name) => self.infer_type_hole(name),
                ast::ExprContext::Load => {
                    let (ty, definition) = self.infer_type_expression_reference(expression);
                    if let Some(materialized) = self.intercept_nested_top_bottom(ty) {
                        return materialized;
                    }
                    self.infer_name_or_attribute_type_expression(ty, definition, expression)
                }
                ast::ExprContext::Invalid => Type::unknown(),
                ast::ExprContext::Store | ast::ExprContext::Del => {
                    todo_type!("Name expression annotation in Store/Del context")
                }
            },

            ast::Expr::Attribute(attribute_expression) => {
                // basedpython: an attribute type over a receiver that is not a plain
                // dotted name — `X[A].x`, and the chains built on it. a dotted name
                // has an established meaning (`mod.Class`, `Outer.Inner`) that the
                // attribute-type reading must not take over, but nothing else here
                // has any meaning at all: this is otherwise the error path below
                if self.is_basedpython_file()
                    && matches!(attribute_expression.ctx, ast::ExprContext::Load)
                    && !is_dotted_name(&attribute_expression.value)
                {
                    return self.infer_attribute_type_expression(attribute_expression);
                }
                if is_dotted_name(expression) {
                    match attribute_expression.ctx {
                        ast::ExprContext::Load => {
                            // basedpython: `float.inf` / `float.nan` in a type
                            // position are the infinity / not-a-number float
                            // literals. infer the receiver once so the builtin
                            // check and the non-`float` fallback share it
                            let (ty, definition) = if self.is_basedpython_file()
                                && let Some(value) =
                                    basedpython_float_constant(&attribute_expression.attr)
                            {
                                let receiver = self.infer_maybe_standalone_expression(
                                    &attribute_expression.value,
                                    TypeContext::default(),
                                );
                                if let Type::ClassLiteral(class) = receiver
                                    && class.is_known(self.db(), KnownClass::Float)
                                {
                                    return Type::unpromotable_float_literal(value);
                                }
                                // receiver isn't the builtin `float` — finish
                                // the normal attribute load with the type we
                                // already inferred, so it isn't inferred twice
                                let resolved = self
                                    .infer_attribute_load_impl(attribute_expression, receiver)
                                    .unwrap_or_else(|recovery_ty| recovery_ty);
                                (resolved.inner_type(), resolved.provenance().definition())
                            } else {
                                self.infer_dotted_type_expression_reference(expression)
                            };
                            if let Some(materialized) = self.intercept_nested_top_bottom(ty) {
                                return materialized;
                            }
                            self.infer_name_or_attribute_type_expression(ty, definition, expression)
                        }
                        ast::ExprContext::Invalid => Type::unknown(),
                        ast::ExprContext::Store | ast::ExprContext::Del => {
                            todo_type!("Attribute expression annotation in Store/Del context")
                        }
                    }
                } else {
                    if !self.in_string_annotation() {
                        self.infer_attribute_expression(attribute_expression);
                    }
                    self.report_invalid_type_expression(
                        expression,
                        format_args!(
                            "Only simple names, dotted names and subscripts \
                            can be used in {}s",
                            self.type_expression_context()
                        ),
                    );
                    Type::unknown()
                }
            }

            ast::Expr::NoneLiteral(_literal) => Type::none(db, env),

            // https://typing.python.org/en/latest/spec/annotations.html#string-annotations
            ast::Expr::StringLiteral(string) => self.infer_string_type_expression(string),

            ast::Expr::Subscript(subscript) => {
                let ast::ExprSubscript {
                    value,
                    slice,
                    ctx: _,
                    range: _,
                    node_index: _,
                    is_typeof,
                    is_type_decoration,
                } = subscript;

                // basedpython: a decorated type `@meta int` is `Annotated[int, meta]`
                // — the type is what it decorates, and the decorator is metadata. It
                // is an ordinary value expression, so it is inferred as one and an
                // unresolved name in it is reported where it is written
                if *is_type_decoration {
                    self.infer_type_decoration_metadata(value);
                    return self.infer_type_expression(slice);
                }

                // basedpython use-site variance — `Container[out T]` /
                // `Container[in T]` / `Container[in out T]`. The parser
                // encoded each marked element as a `Subscript(Name(<marker>,
                // Invalid), inner)`. The result is the same instance type
                // that `Container[T]` would normally produce, but with a
                // per-typevar projection recorded on the specialization;
                // downstream member access consults the projection to
                // implement kotlin-style read/write restrictions.
                if self.is_basedpython_file()
                    && let Some(slice_elements) = use_site_variance_slice_elements(slice)
                {
                    let value_ty = self.infer_expression(value, TypeContext::default());
                    return resolve_use_site_variance(
                        self.db(),
                        env,
                        value_ty,
                        &slice_elements,
                        |elt| self.infer_type_expression(elt),
                    );
                }

                // basedpython `typeof X` desugars to `ty_extensions.TypeOf[X]`
                // for type inference. The synthetic value `Name("typeof")`
                // doesn't resolve, so dispatch on the flag directly
                let (value_ty, definition) = if *is_typeof {
                    (
                        Type::SpecialForm(crate::types::SpecialFormType::TypeOf),
                        None,
                    )
                } else if is_dotted_name(value) {
                    let (value_ty, definition) = self.infer_type_expression_reference(value);
                    (
                        self.finish_expression_type(value, value_ty, TypeContext::default()),
                        definition,
                    )
                } else if self.in_string_annotation() {
                    // a string annotation subscripting anything but a name is already an error,
                    // and inferring what it subscripts would report every name written inside it
                    // as unresolved on top of that
                    (Type::unknown(), None)
                } else {
                    (self.infer_expression(value, TypeContext::default()), None)
                };

                if *is_typeof || is_dotted_name(value) {
                    // Preserve the flag for another `Unpack` so that nested unpacking emits a
                    // diagnostic. Other subscripts are no longer the direct unpack operand.
                    let previously_in_unpack_type_argument =
                        if value_ty == Type::SpecialForm(SpecialFormType::Unpack) {
                            None
                        } else {
                            Some(
                                self.context
                                    .inference_flags
                                    .replace(InferenceFlags::IN_UNPACK_TYPE_ARGUMENT, false),
                            )
                        };
                    let ty = self.infer_subscript_type_expression_no_store(
                        subscript, slice, value_ty, definition,
                    );
                    if let Some(previously_in_unpack_type_argument) =
                        previously_in_unpack_type_argument
                    {
                        self.context.inference_flags.set(
                            InferenceFlags::IN_UNPACK_TYPE_ARGUMENT,
                            previously_in_unpack_type_argument,
                        );
                    }
                    ty
                } else {
                    if !self.in_string_annotation() {
                        // `value` is already inferred above — the basedpython arms need its type
                        // before this point, so unlike upstream it is not computed inside the
                        // dotted-name branch. inferring it again would store a second type for
                        // every expression inside it
                        self.infer_expression(slice, TypeContext::default());
                    }
                    self.report_invalid_type_expression(
                        expression,
                        format_args!(
                            "Only simple names and dotted names can be subscripted in {}s",
                            self.type_expression_context()
                        ),
                    );
                    Type::unknown()
                }
            }

            ast::Expr::BinOp(binary) => {
                match binary.op {
                    // PEP-604 unions are okay, e.g., `int | str`
                    ast::Operator::BitOr => {
                        // basedpython: a `.by` type expression is lowered before it is ever
                        // evaluated, and what the operands would mean *as values* says nothing
                        // about what actually runs: a bare `"foo"` is emitted as `Literal["foo"]`,
                        // a float literal as `float` or as `Literal[1.5]`, and a union that
                        // reaches an old target's runtime as `Union[...]`. every one of those
                        // supports `|`
                        let check_runtime =
                            !self.is_basedpython_file() && self.should_check_runtime_errors(binary);
                        self.infer_union_type_expression(binary, check_runtime)
                    }
                    // basedpython: `A & B` in a type annotation is an
                    // intersection type. core syntax in `.by` / `.byi`,
                    // experimental in standard python
                    ast::Operator::BitAnd => {
                        if !self.is_basedpython_file()
                            && let Some(builder) =
                                self.context.report_lint(&EXPERIMENTAL_SYNTAX, binary)
                        {
                            builder.into_diagnostic("Intersection type syntax is experimental");
                        }

                        let left_ty = self.infer_type_expression(&binary.left);
                        let right_ty = self.infer_type_expression(&binary.right);

                        // the transpiler lowers `A & B` before runtime, so the runtime
                        // `__and__` probe only applies to standard python files
                        if !self.is_basedpython_file() && !ignore_experimental_runtime_errors(self)
                        {
                            // Infer the operands as values to report the types used by the runtime
                            // operation rather than their interpretation as type expressions.
                            let mut speculative_builder = self.speculate_without_diagnostics();
                            let left_value = speculative_builder
                                .infer_expression(&binary.left, TypeContext::default());
                            let right_value = speculative_builder
                                .infer_expression(&binary.right, TypeContext::default());
                            if Type::try_call_bin_op(
                                db,
                                env,
                                left_value,
                                ast::Operator::BitAnd,
                                right_value,
                            )
                            .is_err()
                            {
                                report_unsupported_binary_operation(
                                    &self.context,
                                    binary,
                                    left_value,
                                    right_value,
                                    ast::Operator::BitAnd,
                                );
                            }
                        }

                        IntersectionType::from_two_elements(db, env, left_ty, right_ty)
                    }
                    // anything else is an invalid annotation:
                    op => {
                        // basedpython: a symbolic operation in a type expression,
                        // e.g. `1 + 1`, `A + B`, `1 + typeof d`. evaluate the
                        // operands as types and apply the operator with the same
                        // type-level binary logic ty uses for value expressions, so
                        // `1 + 1` resolves to `Literal[2]`. this reuses literal/type
                        // alias/typevar handling for free via
                        // `infer_binary_expression_type`
                        if self.is_basedpython_file() {
                            let db = self.db();
                            let left_ty = self.infer_type_expression(&binary.left);
                            let right_ty = self.infer_type_expression(&binary.right);
                            // an operation that still mentions a type parameter (e.g.
                            // `Dim + 1`) can't be evaluated until the parameter is
                            // specialized. keep it symbolic so `Array[Dim + 1]`
                            // re-evaluates to `Array[6]` at the call site
                            let operands = [left_ty, right_ty];
                            if DeferredType::is_deferred(db, env, &operands) {
                                return DeferredType::build(
                                    db,
                                    env,
                                    &DeferredOperation::Binary(op),
                                    Box::new(operands),
                                );
                            }
                            let mut state = BinaryInferenceState::default();
                            if let Some(result) = self.infer_binary_expression_type(
                                binary.into(),
                                left_ty,
                                right_ty,
                                op,
                                TypeContext::default(),
                                &mut state,
                            ) {
                                return result;
                            }
                            // operands are already inferred as type expressions
                            // above; the operator just isn't supported between them
                            self.report_invalid_type_expression(
                                expression,
                                format_args!(
                                    "Invalid binary operator `{}` in type annotation",
                                    op.as_str()
                                ),
                            );
                            return Type::unknown();
                        }
                        // Avoid inferring the types of invalid binary expressions that have been
                        // parsed from a string annotation, as they are not present in the semantic
                        // index.
                        if !self.in_string_annotation() {
                            self.infer_binary_expression(binary, TypeContext::default());
                        }
                        self.report_invalid_type_expression(
                            expression,
                            format_args!(
                                "Invalid binary operator `{}` in a {}",
                                op.as_str(),
                                self.type_expression_context()
                            ),
                        );
                        Type::unknown()
                    }
                }
            }

            // =====================================================================================
            // Forms which are invalid in the context of annotation expressions: we infer their
            // nested expressions as normal expressions, but the type of the top-level expression is
            // always `Type::unknown` in these cases.
            // =====================================================================================
            ast::Expr::BytesLiteral(bytes) => {
                // basedpython: bytes literal in type position is the literal type
                if self.is_basedpython_file()
                    && let Some(single_element) = bytes.as_single_part_bytestring()
                {
                    return Type::bytes_literal(self.db(), &single_element.value);
                }
                if let Some(mut diagnostic) = self.report_invalid_type_expression(
                    expression,
                    format_args!(
                        "Bytes literals are not allowed in this context in a {}",
                        self.type_expression_context()
                    ),
                ) {
                    if let Some(single_element) = bytes.as_single_part_bytestring()
                        && let Ok(valid_string) = String::from_utf8(single_element.value.to_vec())
                    {
                        diagnostic.set_primary_annotation_message(format_args!(
                            "Did you mean `typing.Literal[b\"{valid_string}\"]`?"
                        ));
                        diagnostic::autofix_with_literal(
                            &self.context,
                            &mut diagnostic,
                            expression,
                        );
                    }
                }
                Type::unknown()
            }

            ast::Expr::NumberLiteral(ast::ExprNumberLiteral {
                value: ast::Number::Int(int),
                ..
            }) => {
                // basedpython: int literal in type position is the literal type
                if self.is_basedpython_file() {
                    if let Some(int) = int.as_i64() {
                        return Type::int_literal(int);
                    }
                    return KnownClass::Int.to_instance(self.db(), env);
                }
                if let Some(mut diagnostic) = self.report_invalid_type_expression(
                    expression,
                    format_args!(
                        "Int literals are not allowed in this context in a {}",
                        self.type_expression_context()
                    ),
                ) {
                    if let Some(int) = int.as_i64() {
                        diagnostic.set_primary_annotation_message(format_args!(
                            "Did you mean `typing.Literal[{int}]`?"
                        ));
                        diagnostic::autofix_with_literal(
                            &self.context,
                            &mut diagnostic,
                            expression,
                        );
                    }
                }

                Type::unknown()
            }

            ast::Expr::NumberLiteral(ast::ExprNumberLiteral {
                value: ast::Number::Float(v),
                ..
            }) => {
                // basedpython: float literal in type position is the literal type
                if self.is_basedpython_file() {
                    return Type::float_literal(*v);
                }
                self.report_invalid_type_expression(
                    expression,
                    format_args!(
                        "Float literals are not allowed in {}s",
                        self.type_expression_context()
                    ),
                );
                Type::unknown()
            }

            ast::Expr::NumberLiteral(ast::ExprNumberLiteral {
                value: ast::Number::Complex { real, imag },
                ..
            }) => {
                // basedpython: complex literal in type position is the literal type
                if self.is_basedpython_file() {
                    return Type::complex_literal(self.db(), *real, *imag);
                }
                self.report_invalid_type_expression(
                    expression,
                    format_args!(
                        "Complex literals are not allowed in {}s",
                        self.type_expression_context()
                    ),
                );
                Type::unknown()
            }

            ast::Expr::BooleanLiteral(bool_value) => {
                // basedpython: bool literal in type position is the literal type
                if self.is_basedpython_file() {
                    return Type::bool_literal(bool_value.value);
                }
                if let Some(mut diagnostic) = self.report_invalid_type_expression(
                    expression,
                    format_args!(
                        "Boolean literals are not allowed in this context in a {}",
                        self.type_expression_context()
                    ),
                ) {
                    diagnostic.set_primary_annotation_message(format_args!(
                        "Did you mean `typing.Literal[{}]`?",
                        if bool_value.value { "True" } else { "False" }
                    ));
                    diagnostic::autofix_with_literal(&self.context, &mut diagnostic, expression);
                }
                Type::unknown()
            }

            ast::Expr::List(list) => {
                if !self.in_string_annotation() {
                    self.infer_list_expression(list, TypeContext::default());
                }

                if let Some(mut diagnostic) = self.report_invalid_type_expression(
                    expression,
                    format_args!(
                        "List literals are not allowed in this context in a {}",
                        self.type_expression_context()
                    ),
                ) && let [single_element] = &*list.elts
                {
                    let mut speculative_builder = self.speculate_without_diagnostics();
                    let inner_type = speculative_builder.infer_type_expression(single_element);

                    if inner_type.is_hintable(self.db(), env) {
                        let hinted_type =
                            KnownClass::List.to_specialized_instance(db, env, &[inner_type]);

                        diagnostic.set_primary_annotation_message(format_args!(
                            "Did you mean `{}`?",
                            hinted_type.display(db, env),
                        ));
                    }

                    if !single_element.is_starred_expr()
                        && self.can_fix_collection_literal(expression, "list")
                    {
                        diagnostic.help("Replace with `list[...]`");
                        diagnostic.set_fix(Fix::unsafe_edit(Edit::insertion(
                            "list".to_string(),
                            expression.start(),
                        )));
                    }
                }
                Type::unknown()
            }

            ast::Expr::Tuple(tuple) => {
                // basedpython anonymous named tuple type: `(name: T, name: T, ...)`.
                // Returns an *instance* of the synthesized `NamedTuple` class
                // so attribute access (`a.name`) resolves to the field's
                // declared type. Identity is shape-based — two structurally
                // identical anonymous named tuples in the same file resolve
                // to the same class.
                if tuple.is_anon_named_tuple {
                    let class_lit = self.synthesize_anon_named_tuple_class(
                        tuple, /* is_type_form = */ true, None,
                    );
                    return class_lit
                        .to_instance_approximation(self.db(), env)
                        .unwrap_or(class_lit);
                }

                if tuple.has_parameter_shape() {
                    return self.infer_parameter_shape_tuple_type_expression(tuple);
                }

                // basedpython: parenthesized tuples are valid type
                // expressions equivalent to `tuple[...]`, unpacked elements
                // included — `(int, *A)` splices `A` in exactly as
                // `tuple[int, *A]` does
                if tuple.parenthesized && self.is_basedpython_file() {
                    let spec = self.infer_fixed_tuple_elements(
                        tuple,
                        tuple.range(),
                        /* specialization = */ false,
                    );
                    return Type::tuple(TupleType::new(self.db(), env.program(self.db()), spec));
                }

                if tuple.parenthesized {
                    if !self.in_string_annotation() {
                        for element in tuple {
                            self.infer_expression(element, TypeContext::default());
                        }
                    }

                    if let Some(mut diagnostic) = self.report_invalid_type_expression(
                        expression,
                        format_args!(
                            "Tuple literals are not allowed in this context in a {}",
                            self.type_expression_context()
                        ),
                    ) {
                        let mut speculative = self.speculate_without_diagnostics();
                        let inner_types: Vec<Type<'db>> = tuple
                            .elts
                            .iter()
                            .map(|element| speculative.infer_type_expression(element))
                            .collect();

                        if inner_types.iter().all(|ty| ty.is_hintable(self.db(), env)) {
                            let hinted_type = Type::heterogeneous_tuple(db, env, inner_types);
                            diagnostic.set_primary_annotation_message(format_args!(
                                "Did you mean `{}`?",
                                hinted_type.display(db, env),
                            ));
                        }

                        if !tuple.elts.iter().any(ast::Expr::is_starred_expr)
                            && self.can_fix_collection_literal(expression, "tuple")
                        {
                            diagnostic.help("Replace with `tuple[...]`");
                            if let (Some(first_elt), Some(last_elt)) =
                                (tuple.elts.first(), tuple.elts.last())
                            {
                                let tokens = self.module().tokens(db);
                                let first_range =
                                    parenthesized_range(first_elt.into(), tuple.into(), tokens)
                                        .unwrap_or(first_elt.range());
                                let last_range =
                                    parenthesized_range(last_elt.into(), tuple.into(), tokens)
                                        .unwrap_or(last_elt.range());
                                diagnostic.set_fix(Fix::unsafe_edits(
                                    Edit::range_replacement(
                                        "tuple[".to_string(),
                                        TextRange::new(tuple.start(), first_range.start()),
                                    ),
                                    [Edit::range_replacement(
                                        "]".to_string(),
                                        TextRange::new(last_range.end(), tuple.end()),
                                    )],
                                ));
                            } else {
                                diagnostic.set_fix(Fix::unsafe_edit(Edit::range_replacement(
                                    "tuple[()]".to_string(),
                                    tuple.range(),
                                )));
                            }
                        }
                    }
                } else {
                    for element in tuple {
                        self.infer_type_expression(element);
                    }
                }

                Type::unknown()
            }

            ast::Expr::BoolOp(bool_op) => {
                // basedpython: `A or B` / `A and B` in a type annotation are the
                // keyword spellings of union / intersection. allowed only in
                // `.by` / `.byi`
                if self.is_basedpython_file() {
                    self.record_type_read_bool_op(bool_op);
                    let elements: Vec<Type<'db>> = bool_op
                        .values
                        .iter()
                        .map(|value| self.infer_type_expression(value))
                        .collect();
                    return match bool_op.op {
                        ast::BoolOp::Or => {
                            UnionType::from_elements_leave_aliases(self.db(), env, elements)
                        }
                        ast::BoolOp::And => {
                            IntersectionType::from_elements(self.db(), env, elements)
                        }
                    };
                }
                if !self.in_string_annotation() {
                    self.infer_boolean_expression(bool_op, TypeContext::default());
                }
                self.report_invalid_type_expression(
                    expression,
                    format_args!(
                        "Boolean operations are not allowed in {}s",
                        self.type_expression_context()
                    ),
                );
                Type::unknown()
            }

            ast::Expr::Named(named) => {
                // basedpython: a Named with `Invalid` ctx target is a keyword
                // type-arg binding (`A[T=int]`) or anon-NT field — not a walrus.
                // infer the value as a type expression. Position-by-name is
                // not modelled here; for single-typevar generics the position
                // matches naturally.
                if let ast::Expr::Name(n) = named.target.as_ref()
                    && matches!(n.ctx, ast::ExprContext::Invalid)
                    && self.is_basedpython_file()
                {
                    return self.infer_type_expression(&named.value);
                }
                // `*=*Ts` names a whole run of arguments, as `*Ts` does
                if self.is_basedpython_file()
                    && let ParameterField::Variadic { annotation, .. } =
                        ParameterField::of(expression)
                {
                    let run = self.infer_type_expression(annotation);
                    let flags = self.type_expression_flags(annotation);
                    self.store_type_expression_flags(ast::ExprRef::from(expression), flags);
                    return run;
                }
                if !self.in_string_annotation() {
                    self.infer_named_expression(named);
                }
                self.report_invalid_type_expression(
                    expression,
                    format_args!(
                        "Named expressions are not allowed in {}s",
                        self.type_expression_context()
                    ),
                );
                Type::unknown()
            }

            // basedpython: `~` in type position stays a numeric operation on
            // literals (`~0` → `Literal[-1]`); the negation type is spelled
            // `not T`. the `~T` negation syntax applies to standard python only
            ast::Expr::UnaryOp(
                unary @ ast::ExprUnaryOp {
                    op: ast::UnaryOp::Invert,
                    operand,
                    ..
                },
            ) if !self.is_basedpython_file() => {
                if let Some(builder) = self.context.report_lint(&EXPERIMENTAL_SYNTAX, unary) {
                    builder.into_diagnostic("Negation type syntax is experimental");
                }

                let operand_ty = self.infer_type_expression(operand);

                if !ignore_experimental_runtime_errors(self) {
                    let operand_value = self
                        .speculate_without_diagnostics()
                        .infer_expression(operand, TypeContext::default());
                    if let Err(error) = operand_value.try_call_dunder(
                        db,
                        env,
                        "__invert__",
                        CallArguments::none(),
                        TypeContext::default(),
                    ) {
                        self.report_unsupported_unary_operator(
                            unary,
                            ast::UnaryOp::Invert,
                            operand_value,
                            "__invert__",
                            Some(&error),
                        );
                    }
                }

                operand_ty.negate(db, env)
            }

            ast::Expr::UnaryOp(unary) => {
                // basedpython: `not T` in type position is sugar for
                // `ty_extensions.Not[T]` — the negation type. Compute the
                // inner type and apply the Not special form via inference
                if matches!(unary.op, ast::UnaryOp::Not) && self.is_basedpython_file() {
                    let inner = self.infer_type_expression(&unary.operand);
                    return inner.negate(self.db(), env);
                }
                // basedpython: `-float.inf` is the negative-infinity float
                // literal (`-float.nan` stays nan). the exact `-float.<inf|nan>`
                // shape produces an *unpromotable* float literal, which the
                // generic numeric handling below would not preserve
                if self.is_basedpython_file()
                    && matches!(unary.op, ast::UnaryOp::USub)
                    && let ast::Expr::Attribute(attr) = &*unary.operand
                    && basedpython_float_constant(&attr.attr).is_some()
                    && let ast::Expr::Name(name) = &*attr.value
                    && name.id.as_str() == "float"
                {
                    let inner = self.infer_type_expression(&unary.operand);
                    if let Type::LiteralValue(literal) = inner
                        && let LiteralValueTypeKind::Float(value) = literal.kind()
                    {
                        return Type::unpromotable_float_literal(-value.as_f64());
                    }
                    // shape matched but `float` was shadowed — `inner` is
                    // already inferred and stored, so report without re-running
                    // value inference on the operand
                    self.report_invalid_type_expression(
                        expression,
                        format_args!(
                            "Unary operations are not allowed in {}s",
                            self.type_expression_context()
                        ),
                    );
                    return Type::unknown();
                }
                // basedpython: `T?` in type position is the optional type
                // `T | None`. a nested optional (`T??`) cannot collapse into a
                // union (the outer- and inner-`None` states would merge), so
                // each extra layer is a wrapped optional, `Some[T?] | None`:
                // `None` is the absent case and the runtime wrapper `Some(…)`
                // makes is the present one. `?` over a *bare type variable* is
                // wrapped too (`Some[T] | None`), because specializing a plain
                // `T | None` with an optional `T` would flatten the layer
                // (`f[T](t: T) -> T?` called with `int | None` must yield
                // `int??`, not `int | None`). a generic optional's values are
                // therefore constructed with `Some(…)` / `None`, matching the
                // wrapped runtime convention regardless of what `T` binds to
                if matches!(unary.op, ast::UnaryOp::Optional) && self.is_basedpython_file() {
                    let inner = self.infer_type_expression(&unary.operand);
                    let operand_is_optional = matches!(
                        &*unary.operand,
                        ast::Expr::UnaryOp(operand)
                            if matches!(operand.op, ast::UnaryOp::Optional)
                    );
                    // `Self` is the one type variable that can never bind to an
                    // optional: it stands for the enclosing class, so `Self?` has
                    // no inner layer to keep apart and is the plain union. a `_` is filled by
                    // the value, whose own type says what is optional about it
                    if operand_is_optional
                        || matches!(inner, Type::TypeVar(typevar)
                            if !typevar.is_typing_self(self.db()) && !typevar.is_hole(self.db()))
                    {
                        return Type::wrapped_optional(self.db(), env, inner);
                    }
                    let decomposition = UnionType::from_elements_leave_aliases(
                        self.db(),
                        env,
                        [inner, Type::none(self.db(), env)],
                    );
                    return decomposition;
                }
                // basedpython: a unary numeric operation in a type expression,
                // e.g. `-3` → `Literal[-3]` or `~0` → `Literal[-1]`. evaluate the
                // operand as a type and apply the operator with the same unary
                // logic ty uses for value expressions, mirroring the symbolic
                // binary-operation handling above
                if self.is_basedpython_file()
                    && matches!(
                        unary.op,
                        ast::UnaryOp::USub | ast::UnaryOp::UAdd | ast::UnaryOp::Invert
                    )
                {
                    let db = self.db();
                    let operand_ty = self.infer_type_expression(&unary.operand);
                    let operands = [operand_ty];
                    if DeferredType::is_deferred(db, env, &operands) {
                        return DeferredType::build(
                            db,
                            env,
                            &DeferredOperation::Unary(unary.op),
                            Box::new(operands),
                        );
                    }
                    return self.infer_unary_expression_type(unary, operand_ty, None);
                }
                if !self.in_string_annotation() {
                    self.infer_unary_expression(unary);
                }
                self.report_invalid_type_expression(
                    expression,
                    format_args!(
                        "Unary operations are not allowed in {}s",
                        self.type_expression_context()
                    ),
                );
                Type::unknown()
            }

            ast::Expr::Lambda(lambda_expression) => {
                if !self.in_string_annotation() {
                    self.infer_lambda_expression(lambda_expression, TypeContext::default());
                }
                self.report_invalid_type_expression(
                    expression,
                    format_args!(
                        "`lambda` expressions are not allowed in {}s",
                        self.type_expression_context()
                    ),
                );
                Type::unknown()
            }

            ast::Expr::If(if_expression) => {
                if !self.in_string_annotation() {
                    self.infer_if_expression(if_expression, TypeContext::default());
                }
                self.report_invalid_type_expression(
                    expression,
                    format_args!(
                        "`if` expressions are not allowed in {}s",
                        self.type_expression_context()
                    ),
                );
                Type::unknown()
            }

            ast::Expr::Dict(dict) => {
                // basedpython: `{"key": T, ...}` in a type position is sugar
                // for a synthesized `TypedDict` subclass. Identity is shape-
                // based so the same shape resolves to the same class.
                if self.is_basedpython_file()
                    && let Some(ty) = self.synthesize_typed_dict_literal(dict)
                {
                    return ty;
                }
                if !self.in_string_annotation() {
                    self.infer_dict_expression(dict, TypeContext::default());
                }
                if let Some(mut diagnostic) = self.report_invalid_type_expression(
                    expression,
                    format_args!(
                        "Dict literals are not allowed in {}s",
                        self.type_expression_context()
                    ),
                ) && let [
                    ast::DictItem {
                        key: Some(key),
                        value,
                    },
                ] = &*dict.items
                {
                    let mut speculative = self.speculate_without_diagnostics();
                    let key_type = speculative.infer_type_expression(key);
                    let value_type = speculative.infer_type_expression(value);
                    if key_type.is_hintable(self.db(), env)
                        && value_type.is_hintable(self.db(), env)
                    {
                        let hinted_type = KnownClass::Dict.to_specialized_instance(
                            db,
                            env,
                            &[key_type, value_type],
                        );
                        diagnostic.set_primary_annotation_message(format_args!(
                            "Did you mean `{}`?",
                            hinted_type.display(db, env),
                        ));
                    }
                    if self.can_fix_collection_literal(expression, "dict") {
                        let tokens = self.module().tokens(db);
                        let key_range = parenthesized_range(key.into(), dict.into(), tokens)
                            .unwrap_or(key.range());
                        let value_range = parenthesized_range(value.into(), dict.into(), tokens)
                            .unwrap_or(value.range());
                        diagnostic.help("Replace with `dict[...]`");
                        diagnostic.set_fix(Fix::unsafe_edits(
                            Edit::range_replacement(
                                "dict[".to_string(),
                                TextRange::new(dict.start(), key_range.start()),
                            ),
                            [
                                Edit::range_replacement(
                                    ", ".to_string(),
                                    TextRange::new(key_range.end(), value_range.start()),
                                ),
                                Edit::range_replacement(
                                    "]".to_string(),
                                    TextRange::new(value_range.end(), dict.end()),
                                ),
                            ],
                        ));
                    }
                }
                Type::unknown()
            }

            ast::Expr::Set(set) => {
                if !self.in_string_annotation() {
                    self.infer_set_expression(set, TypeContext::default());
                }
                if let Some(mut diagnostic) = self.report_invalid_type_expression(
                    expression,
                    format_args!(
                        "Set literals are not allowed in {}s",
                        self.type_expression_context()
                    ),
                ) && let [single_element] = &*set.elts
                {
                    let mut speculative_builder = self.speculate_without_diagnostics();
                    let inner_type = speculative_builder.infer_type_expression(single_element);

                    if inner_type.is_hintable(self.db(), env) {
                        let hinted_type =
                            KnownClass::Set.to_specialized_instance(db, env, &[inner_type]);

                        diagnostic.set_primary_annotation_message(format_args!(
                            "Did you mean `{}`?",
                            hinted_type.display(db, env),
                        ));
                    }

                    if !single_element.is_starred_expr()
                        && self.can_fix_collection_literal(expression, "set")
                    {
                        let element_range = parenthesized_range(
                            single_element.into(),
                            set.into(),
                            self.module().tokens(db),
                        )
                        .unwrap_or(single_element.range());
                        diagnostic.help("Replace with `set[...]`");
                        diagnostic.set_fix(Fix::unsafe_edits(
                            Edit::range_replacement(
                                "set[".to_string(),
                                TextRange::new(set.start(), element_range.start()),
                            ),
                            [Edit::range_replacement(
                                "]".to_string(),
                                TextRange::new(element_range.end(), set.end()),
                            )],
                        ));
                    }
                }
                Type::unknown()
            }

            ast::Expr::DictComp(dictcomp) => {
                if !self.in_string_annotation() {
                    self.infer_dict_comprehension_expression(dictcomp, TypeContext::default());
                }
                self.report_invalid_type_expression(
                    expression,
                    format_args!(
                        "Dict comprehensions are not allowed in {}s",
                        self.type_expression_context()
                    ),
                );
                Type::unknown()
            }

            ast::Expr::ListComp(listcomp) => {
                if !self.in_string_annotation() {
                    self.infer_list_comprehension_expression(listcomp, TypeContext::default());
                }
                self.report_invalid_type_expression(
                    expression,
                    format_args!(
                        "List comprehensions are not allowed in {}s",
                        self.type_expression_context()
                    ),
                );
                Type::unknown()
            }

            ast::Expr::SetComp(setcomp) => {
                if !self.in_string_annotation() {
                    self.infer_set_comprehension_expression(setcomp, TypeContext::default());
                }
                self.report_invalid_type_expression(
                    expression,
                    format_args!(
                        "Set comprehensions are not allowed in {}s",
                        self.type_expression_context()
                    ),
                );
                Type::unknown()
            }

            ast::Expr::Generator(generator) => {
                if !self.in_string_annotation() {
                    self.infer_generator_expression(generator, TypeContext::default());
                }
                self.report_invalid_type_expression(
                    expression,
                    format_args!(
                        "Generator expressions are not allowed in {}s",
                        self.type_expression_context()
                    ),
                );
                Type::unknown()
            }

            ast::Expr::Await(await_expression) => {
                if !self.in_string_annotation() {
                    self.infer_await_expression(await_expression, TypeContext::default());
                }
                self.report_invalid_type_expression(
                    expression,
                    format_args!(
                        "`await` expressions are not allowed in {}s",
                        self.type_expression_context()
                    ),
                );
                Type::unknown()
            }

            ast::Expr::Yield(yield_expression) => {
                if !self.in_string_annotation() {
                    self.infer_yield_expression(yield_expression);
                }
                self.report_invalid_type_expression(
                    expression,
                    format_args!(
                        "`yield` expressions are not allowed in {}s",
                        self.type_expression_context()
                    ),
                );
                Type::unknown()
            }

            ast::Expr::YieldFrom(yield_from) => {
                if !self.in_string_annotation() {
                    self.infer_yield_from_expression(yield_from);
                }
                self.report_invalid_type_expression(
                    expression,
                    format_args!(
                        "`yield from` expressions are not allowed in {}s",
                        self.type_expression_context()
                    ),
                );
                Type::unknown()
            }

            ast::Expr::PredicateElse(predicate) => {
                // basedpython: `a is T else a is not U` narrows each outcome on its own, which
                // no return type spells. the call returns a `bool`, and what it narrows rides
                // on the signature's guard, built from the types inferred here
                let ast::ExprPredicateElse {
                    when_true,
                    when_false,
                    ..
                } = predicate;
                // each side's place is a label rather than a reference, so only the types it
                // tests against are inferred; anything else on a side is inferred whole
                for side in [when_true.as_ref(), when_false.as_ref()] {
                    match side {
                        ast::Expr::Compare(compare) => {
                            for comparator in compare.comparators() {
                                self.infer_type_expression(comparator);
                            }
                            self.store_expression_type(side, Type::unknown());
                        }
                        // `...` is no form here, which the diagnostic below says
                        ast::Expr::BooleanLiteral(_) | ast::Expr::EllipsisLiteral(_) => {
                            self.store_expression_type(side, Type::unknown());
                        }
                        other => {
                            self.infer_type_expression(other);
                        }
                    }
                }

                if !self.is_basedpython_file()
                    || ruff_python_ast::helpers::predicate_guard(expression).is_none()
                {
                    if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, expression)
                    {
                        let mut diagnostic = builder.into_diagnostic(
                            "A narrowing predicate with `else` narrows one place: \
                             `place is T else place is not U`, or `place is T else False`",
                        );
                        diagnostic.info(
                            "the `else` side says what a false result means about the place the \
                             predicate names",
                        );
                    }
                    return Type::unknown();
                }
                // what a false result rules out has to be among what a true one allows: a value
                // of a type the `else` side rules out and the true side leaves out could make the
                // call neither, and every caller would treat the code after it as unreachable
                if let Some(ruff_python_ast::helpers::ReturnGuard {
                    form:
                        ruff_python_ast::helpers::ReturnGuardForm::PredicateElse {
                            ty: narrowed,
                            otherwise: Some(excluded),
                        },
                    ..
                }) = ruff_python_ast::helpers::predicate_guard(expression)
                {
                    let narrowed_ty = self.expression_type(narrowed);
                    let excluded_ty = self.expression_type(excluded);
                    if !excluded_ty.is_assignable_to(self.db(), env, narrowed_ty)
                        && let Some(builder) =
                            self.context.report_lint(&INVALID_TYPE_FORM, &**when_false)
                    {
                        let mut diagnostic = builder.into_diagnostic(format_args!(
                            "The `else` side rules out `{}`, which the predicate does not narrow to",
                            excluded_ty.display(self.db(), env),
                        ));
                        diagnostic.info(format_args!(
                            "a call is true only where the place is `{}`, and false only where it \
                             is not `{}`, so a value that is both is neither",
                            narrowed_ty.display(self.db(), env),
                            excluded_ty.display(self.db(), env),
                        ));
                    }
                }
                KnownClass::Bool.to_instance(self.db(), env)
            }

            ast::Expr::Compare(compare) => {
                // basedpython: `a is T` in return-type position is sugar
                // for `typing.TypeIs[T]`. Single `is` op with a Name lhs
                // and a single comparator. Compute the inner type and
                // wrap it via `KnownInstanceType::TypeIs`-equivalent
                // semantics
                if self.is_basedpython_file()
                    && compare.ops.len() == 1
                    && matches!(compare.ops[0], ast::CmpOp::Is)
                    && is_narrowing_predicate_place(compare.first_operand())
                    && let [target] = compare.comparators()
                {
                    // skip resolving the lhs place — `a is T` in return-type
                    // position is a labeled annotation, not a reference; the
                    // forward transpile drops the name when lowering to
                    // `TypeIs[T]`. we don't infer the name here, but we
                    // still need to seed the expression cache with a sentinel
                    // type so other passes don't choke
                    let _ = compare.first_operand();
                    let narrowed = self.infer_type_expression(target);
                    let expanded = narrowed.expand_eagerly(self.db(), env);
                    if expanded.is_divergent() {
                        return expanded;
                    }
                    return crate::types::TypeIsType::from_type_expression(self.db(), narrowed);
                }
                // basedpython: `a is not T` reads like the predicate negated, but nothing in
                // python's typing narrows to everything but a type. the place is a label, as
                // in the predicate, so only the type is inferred
                if self.is_basedpython_file()
                    && let Some(negated) =
                        ruff_python_ast::helpers::negated_narrowing_predicate(expression)
                {
                    for comparator in negated.comparators() {
                        self.infer_type_expression(comparator);
                    }
                    if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, expression)
                    {
                        let mut diagnostic = builder.into_diagnostic(
                            "A narrowing predicate cannot be negated: `is not` would narrow to \
                             everything but the type, which `TypeIs` cannot express",
                        );
                        diagnostic.info(
                            "write the predicate as `is` and negate the call where it is used",
                        );
                    }
                    return Type::unknown();
                }
                // basedpython: a callable type's return binds tighter than a comparison, as it
                // does than `|`, so `(x: object) -> x is int` tests the callable type `(x:
                // object) -> x` rather than narrowing `x`. its return names a parameter, which
                // is no type, so only the type tested for is inferred
                if self.is_basedpython_file()
                    && matches!(&*compare.ops, [ast::CmpOp::Is | ast::CmpOp::IsNot])
                    && let ast::Expr::CallableType(callable) = compare.first_operand()
                    && is_narrowing_predicate_place(&callable.returns)
                {
                    for comparator in compare.comparators() {
                        self.infer_type_expression(comparator);
                    }
                    if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, expression)
                    {
                        let mut diagnostic = builder.into_diagnostic(
                            "`is` takes the whole callable type here: a callable type's return \
                             binds tighter than a comparison",
                        );
                        diagnostic.info(
                            "parenthesize the narrowing predicate the callable returns, as in \
                             `(x: object) -> (x is int)`",
                        );
                    }
                    return Type::unknown();
                }
                // basedpython: a rich comparison in a type expression folds like it
                // does on values (`1 < 2` → `Literal[True]`), and is kept symbolic
                // while an operand still mentions a type parameter so `I < 2` can
                // re-fold once `I` is specialized
                if self.is_basedpython_file()
                    && compare.ops.len() == 1
                    && matches!(
                        compare.ops[0],
                        ast::CmpOp::Eq
                            | ast::CmpOp::NotEq
                            | ast::CmpOp::Lt
                            | ast::CmpOp::LtE
                            | ast::CmpOp::Gt
                            | ast::CmpOp::GtE
                    )
                    && let [comparator] = compare.comparators()
                {
                    let db = self.db();
                    let left_ty = self.infer_type_expression(compare.first_operand());
                    let right_ty = self.infer_type_expression(comparator);
                    return DeferredType::build(
                        db,
                        env,
                        &DeferredOperation::Compare(compare.ops[0]),
                        Box::new([left_ty, right_ty]),
                    );
                }
                // in a `.by` file a comparison *is* allowed here — the arm above
                // folds one — so saying they are not allowed at all contradicts
                // the line beside it. name the shape that does fold instead.
                //
                // the operands are inferred as the type expressions they are,
                // rather than through `infer_compare_expression`, which resolves
                // the operator and would pile an `unsupported-operator` about
                // comparing two *types* on top — noise the reader cannot act on
                if self.is_basedpython_file() {
                    self.infer_type_expression(compare.first_operand());
                    for comparator in compare.comparators() {
                        self.infer_type_expression(comparator);
                    }
                    let what = if compare.ops.len() > 1 {
                        "A chained comparison"
                    } else {
                        "An identity or membership comparison"
                    };
                    self.report_invalid_type_expression(
                        expression,
                        format_args!(
                            "{what} has no symbolic fold, so it is not allowed in {}s; \
                             only a single `==`, `!=`, `<`, `<=`, `>` or `>=` folds",
                            self.type_expression_context()
                        ),
                    );
                    return Type::unknown();
                }
                if !self.in_string_annotation() {
                    self.infer_compare_expression(compare);
                }
                self.report_invalid_type_expression(
                    expression,
                    format_args!(
                        "Comparison expressions are not allowed in {}s",
                        self.type_expression_context()
                    ),
                );
                Type::unknown()
            }

            ast::Expr::Call(call_expr) => {
                // basedpython: a method call in a type expression folds like it does on
                // values (`"ab".startswith("a")` → `Literal[True]`), and is kept symbolic
                // while the receiver still mentions a type parameter, so
                // `S.startswith("foo")` (with `S: str`) re-folds once `S` is specialized.
                // the receiver is inferred as a type expression, so a bare type parameter
                // denotes an instance of its bound (`Type::TypeVar`), the same view a
                // method body has of a value of that type. a plain call of a type
                // parameter is the arm below
                if self.is_basedpython_file()
                    && !self.in_string_annotation()
                    && let ast::Expr::Attribute(method) = &*call_expr.func
                {
                    let db = self.db();
                    let receiver_ty = self.infer_type_expression(&method.value);
                    let callee_ty = receiver_ty
                        .member(db, env, method.attr.as_str())
                        .ignore_possibly_undefined()
                        .unwrap_or_else(Type::unknown);
                    // record a type for the method-access node so the expression map
                    // stays complete (the receiver and arguments store themselves)
                    self.store_expression_type(&call_expr.func, callee_ty);
                    let arguments = self.infer_call_type_arguments(&call_expr.arguments);
                    let (operation, operands) = call_operation(callee_ty, arguments);
                    return DeferredType::build(db, env, &operation, operands);
                }
                // basedpython: a plain call names the type calling a value of the callee's
                // type with values of the argument types returns, so `Fn(A, B)` (with
                // `Fn: (A, object) -> object`) is what calling an `Fn` with an `A` and a `B`
                // gives once `Fn` is known
                if self.is_basedpython_file() && !self.in_string_annotation() {
                    return self.infer_call_type_expression(call_expr);
                }
                if !self.in_string_annotation() {
                    self.infer_call_expression(call_expr, TypeContext::default());
                }
                self.report_invalid_type_expression(
                    expression,
                    format_args!(
                        "Function calls are not allowed in {}s",
                        self.type_expression_context()
                    ),
                );
                Type::unknown()
            }

            // basedpython: an f-string in a type position is a template literal
            // type — the set of strings its pattern produces
            ast::Expr::FString(fstring) if self.is_basedpython_file() => {
                self.infer_template_literal_type_expression(fstring)
            }

            ast::Expr::FString(fstring) => {
                if !self.in_string_annotation() {
                    self.infer_fstring_expression(fstring);
                }
                self.report_invalid_type_expression(
                    expression,
                    format_args!(
                        "F-strings are not allowed in {}s",
                        self.type_expression_context(),
                    ),
                );
                Type::unknown()
            }

            ast::Expr::TString(tstring) => {
                if !self.in_string_annotation() {
                    self.infer_tstring_expression(tstring);
                }
                self.report_invalid_type_expression(
                    expression,
                    format_args!(
                        "T-strings are not allowed in {}s",
                        self.type_expression_context()
                    ),
                );
                Type::unknown()
            }

            ast::Expr::Slice(slice) => {
                if !self.in_string_annotation() {
                    self.infer_slice_expression(slice);
                }
                self.report_invalid_type_expression(
                    expression,
                    format_args!(
                        "Slices are not allowed in {}s",
                        self.type_expression_context()
                    ),
                );
                Type::unknown()
            }

            ast::Expr::Statement(_) => {
                // the wrapped statement is not inferred here: a type expression is
                // not a control-flow position, so the semantic index recorded no
                // definitions for it
                self.report_invalid_type_expression(
                    expression,
                    format_args!(
                        "Statement expressions are not allowed in {}s",
                        self.type_expression_context()
                    ),
                );
                Type::unknown()
            }

            ast::Expr::IpyEscapeCommand(_) => {
                self.report_invalid_type_expression(
                    expression,
                    format_args!(
                        "IPython escape commands are not allowed in {}s",
                        self.type_expression_context()
                    ),
                );
                Type::unknown()
            }

            ast::Expr::EllipsisLiteral(_) if self.gradual_reading().is_explicit() => {
                if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, expression) {
                    let mut diagnostic =
                        builder.into_diagnostic("`...` is a whole parameter list, not a type");
                    if self.is_basedpython_file() {
                        diagnostic.help(
                            "any number of `T` is `*: T`, and any parameters at all are \
                             `*: *, **: *`",
                        );
                    }
                }
                Type::unknown()
            }

            ast::Expr::EllipsisLiteral(_) => {
                self.report_invalid_type_expression(
                    expression,
                    format_args!(
                        "`...` is not allowed in this context in a {}",
                        self.type_expression_context(),
                    ),
                );
                Type::unknown()
            }

            ast::Expr::Starred(starred) => self.infer_starred_type_expression(starred),

            // basedpython: `(int, str) -> bool` sugar for `Callable[[int, str], bool]`
            // `(...) -> R` — a single bare ellipsis parameter list is the
            // gradual "any arguments" callable, equivalent to `Callable[..., R]`
            ast::Expr::CallableType(callable) if callable.type_params().is_some() => {
                self.infer_generic_callable_type(callable)
            }
            ast::Expr::CallableType(callable) => self.infer_callable_arrow(callable, None),

            // basedpython: `protocol(a: int; def f(self) -> int)` — an inline structural protocol
            ast::Expr::ProtocolType(protocol) => self.synthesize_inline_protocol(protocol),

            // a method member is only meaningful inside `protocol(...)`, which consumes it
            // directly rather than recursing through this dispatch
            ast::Expr::ProtocolMethod(method) => {
                let ty = self.infer_protocol_method_signature(method);
                if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, method) {
                    builder.into_diagnostic(
                        "A `def` method member is only valid inside an inline `protocol(...)` \
                         type",
                    );
                }
                ty
            }
        }
    }

    /// basedpython: a parameter-shape tuple in type position. two sub-cases:
    ///   * variadic (`(*args: T)`, `(int, *args: T, str)`, `(*: T)`): a real variable-length
    ///     tuple type, so assignability matches `tuple[T, ...]` semantics
    ///   * fixed with markers (`(int, /, name: T)`): the names are dropped, giving a
    ///     heterogeneous `tuple[...]`
    ///
    /// a tuple with named fields and neither is an anonymous named tuple, which the parser flags
    /// and [`Self::infer_type_expression_no_store`] handles. a keyword variadic collects keyword
    /// arguments, which a tuple has no place for, so it is only valid in a parameter list
    ///
    /// kept out of [`Self::infer_type_expression_no_store`], which recurses once per nesting
    /// level of a type expression: an unoptimized build gives every local of every arm its own
    /// stack slot in that one frame
    // an optimizing build would inline it back into that frame
    #[inline(never)]
    fn infer_parameter_shape_tuple_type_expression(&mut self, tuple: &ast::ExprTuple) -> Type<'db> {
        if let Some(keyword_variadic) = tuple.elts.iter().find(|elt| {
            matches!(
                ParameterField::of(elt),
                ParameterField::KeywordVariadic { .. } | ParameterField::KeywordUnpack(_)
            )
        }) {
            if let Some(builder) = self
                .context
                .report_lint(&INVALID_TYPE_FORM, keyword_variadic)
            {
                builder.into_diagnostic(
                    "A keyword variadic is only valid in a callable's parameter list, not in a \
                     tuple type",
                );
            }
            for elt in &tuple.elts {
                let annotation = match ParameterField::of(elt) {
                    ParameterField::Named { annotation, .. }
                    | ParameterField::Variadic { annotation, .. }
                    | ParameterField::KeywordVariadic { annotation, .. }
                    | ParameterField::Unpack(annotation)
                    | ParameterField::KeywordUnpack(annotation)
                    | ParameterField::Positional(annotation) => annotation,
                };
                self.infer_type_expression(annotation);
            }
            return Type::unknown();
        }
        if let Some(ty) = self.lower_parameter_shape_to_tuple_type(tuple) {
            return ty;
        }
        let elt_tys: Vec<Type<'db>> = tuple
            .elts
            .iter()
            .map(|e| match e {
                ast::Expr::Named(n) => self.infer_type_expression(&n.value),
                _ => self.infer_type_expression(e),
            })
            .collect();
        Type::heterogeneous_tuple(self.db(), self.program_environment(), elt_tys)
    }

    /// basedpython: the callable type of a method member of an inline protocol,
    /// `def f(self, x: int) -> str`.
    ///
    /// The receiver is a parameter *name* rather than a type, so the parser marks it as a label
    /// and it is turned into an unannotated positional parameter here — under the parameter-spec
    /// encoding a bare name is a positional-only parameter's *type*, which is what every later
    /// parameter still means.
    pub(super) fn infer_protocol_method_signature(
        &mut self,
        method: &ast::ExprProtocolMethod,
    ) -> Type<'db> {
        let ast::Expr::CallableType(signature) = method.signature.as_ref() else {
            return self.infer_type_expression(&method.signature);
        };
        let receiver = signature.args.first().and_then(|first| match first {
            ast::Expr::Name(name) if name.ctx.is_invalid() => Some(name),
            _ => None,
        });
        self.infer_callable_arrow(signature, receiver)
    }

    /// basedpython: `(int, str) -> bool`, sugar for `Callable[[int, str], bool]`.
    ///
    /// `receiver` is the implicit first parameter of a protocol method member, which is excluded
    /// from `callable.args` interpreted as types. It is `None` for a plain callable arrow.
    /// basedpython: infers a generic callable type, `[T](x: T) -> T`, which binds its type
    /// parameters in a scope of its own. its parameters and return type are inferred in that
    /// scope, which records the callable's type under the callable, so it is read from there
    fn infer_generic_callable_type(&mut self, callable: &ast::ExprCallableType) -> Type<'db> {
        let db = self.db();
        // a string annotation is parsed as it is inferred, so the semantic index made no scope
        // for a callable inside one, and its type parameters have no definitions to bind
        let scope = if self.in_string_annotation() {
            None
        } else {
            self.index
                .try_node_scope(NodeWithScopeRef::CallableTypeParameters(callable))
        };
        let Some(scope) = scope else {
            if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, callable) {
                builder.into_diagnostic(
                    "A generic callable type is not allowed in a string annotation",
                );
            }
            return Type::unknown();
        };
        let scope = scope.to_scope_id(db, self.program_file());
        infer_scope_types(db, scope, TypeContext::default())
            .expression_type(ast::ExprRef::from(callable))
    }

    /// basedpython: infers the scope a generic callable type, `[T](x: T) -> T`, binds its type
    /// parameters in. the type parameters are inferred first, then the callable with them in
    /// scope, and the callable's type, generic over them, is recorded under the callable for the
    /// enclosing scope to read
    pub(super) fn infer_callable_type_params(&mut self, callable: &ast::ExprCallableType) {
        let db = self.db();
        let Some(type_params) = callable.type_params() else {
            return;
        };
        let Some(binding_context) = callable_type_binding_context(db, self.index, callable) else {
            return;
        };
        let previous_typevar_binding_context =
            self.typevar_binding_context.replace(binding_context);
        self.infer_type_parameters(type_params, TypeParamReification::CallableType);
        let callable_type = self.infer_callable_arrow(callable, None);
        self.typevar_binding_context = previous_typevar_binding_context;
        let callable_type = match (
            callable_type,
            GenericContext::from_type_params(db, self.index, binding_context, type_params),
        ) {
            (Type::Callable(callable_type), Some(generic_context)) => {
                Type::Callable(CallableType::new(
                    db,
                    CallableSignature::from_overloads(
                        callable_type
                            .signatures(db)
                            .overloads
                            .iter()
                            .map(|signature| {
                                let mut signature = signature.clone();
                                signature.generic_context = Some(generic_context);
                                signature
                            }),
                    ),
                    callable_type.kind(db),
                ))
            }
            (callable_type, _) => callable_type,
        };
        self.expressions
            .insert(ast::ExprRef::from(callable).into(), callable_type);
    }

    pub(super) fn infer_callable_arrow(
        &mut self,
        callable: &ast::ExprCallableType,
        receiver: Option<&ast::ExprName>,
    ) -> Type<'db> {
        let db = self.db();
        let receiver_offset = usize::from(receiver.is_some());
        let args = &callable.args[receiver_offset..];
        let receiver_parameter =
            || receiver.map(|name| Parameter::positional_or_keyword(name.id.clone()));
        // basedpython: the *implicit* receiver of `int.() -> str` — a type rather than a
        // parameter name, and never spelled on the same callable as a method receiver.
        // Inferred before any early return so its type expression always gets a type
        let implicit_receiver = self.infer_receiver_parameter(callable);

        // `(...) -> R` takes parameters nothing is known about, so it is the type of every
        // callable returning `R` and can't be called. a module that follows the typing spec, as the
        // bundled stubs do, has it accept any arguments instead, as `Callable[..., R]` does
        if let [ast::Expr::EllipsisLiteral(ellipsis)] = args {
            self.check_whole_parameter_list(ellipsis);
            let return_type = self.infer_type_expression(&callable.returns);
            // an implicit receiver survives the gradual rest as a concatenated prefix, while the
            // top parameters already stand for a list that starts with one
            let parameters = match implicit_receiver {
                Some(implicit_receiver) if !self.gradual_reading().is_explicit() => {
                    Parameters::concatenate(db, vec![implicit_receiver], ConcatenateTail::Gradual)
                }
                _ => self.ellipsis_parameters(),
            };
            let signature =
                self.finish_callable_signature(callable, Signature::new(parameters, return_type));
            return Type::single_callable(db, signature);
        }

        // basedpython: a bare `**P` unpacks a parameter pack — `(**P) -> R` is
        // `Callable[P, R]` and `(T1, …, **P) -> R` is
        // `Callable[Concatenate[T1, …, P], R]`. the same spelling unpacks a
        // keyword-variadic pack, whose value contributes keyword-only
        // parameters instead of positional ones. what follows the pack is
        // keyword-only, added to whatever it stands for: `(**P, k: K) -> R`.
        // an annotated `**kwargs: T` is left to the ordinary variadic handling
        if let Some((pack_index, paramspec_expr)) =
            args.iter()
                .enumerate()
                .find_map(|(index, arg)| match ParameterField::of(arg) {
                    ParameterField::KeywordUnpack(pack) if pack.is_name_expr() => {
                        Some((index, pack))
                    }
                    _ => None,
                })
        {
            let (prefix, rest) = args.split_at(pack_index);
            let suffix = &rest[1..];
            // resolve the bare name; only a parameter pack takes this path (a
            // plain `**kwargs` that isn't one falls through to the ordinary
            // variadic handling below)
            let prev = self
                .context
                .inference_flags
                .replace(InferenceFlags::ALLOW_PARAMSPEC_TYPE_EXPR, true);
            let ps_ty = self.infer_type_expression_no_store(paramspec_expr);
            self.context
                .inference_flags
                .set(InferenceFlags::ALLOW_PARAMSPEC_TYPE_EXPR, prev);
            if let Type::TypeVar(tv) = ps_ty
                && tv.is_parameter_pack(db)
            {
                // the speculative resolution above deliberately does not store, so the
                // fall-through can infer the same node itself. this branch consumes it
                // instead, so record the type — the transpiler reads it back to pick
                // the matching lowering
                self.store_expression_type(paramspec_expr, ps_ty);
                let prefix_params: Vec<Parameter<'db>> = receiver_parameter()
                    .into_iter()
                    .chain(implicit_receiver)
                    .chain(prefix.iter().enumerate().map(|(index, t)| {
                        Parameter::positional_only(None)
                            .with_annotated_type(self.infer_type_expression(t))
                            .with_modifiers(callable.parameter_modifiers(receiver_offset + index))
                    }))
                    .collect();
                let suffix_params =
                    self.infer_parameter_spec_elements(suffix, None, Some(0), |index| {
                        callable.parameter_modifiers(receiver_offset + pack_index + 1 + index)
                    });
                let suffix_is_valid = self.check_parameter_pack_suffix(
                    callable,
                    receiver_offset + pack_index,
                    suffix,
                    &suffix_params,
                );
                let return_type = self.infer_type_expression(&callable.returns);
                let parameters = if !suffix_is_valid {
                    Parameters::unknown()
                } else if !suffix_params.is_empty() || prefix_params.is_empty() {
                    // `(**P)` is `Callable[P, R]`, and `(T1, …, **P, k: K)` is what `P` stands
                    // for after `T1, …`, with `k` added
                    Parameters::paramspec_with_suffix(db, prefix_params, tv, suffix_params)
                } else {
                    // `(T1, …, **P)` — `Callable[Concatenate[T1, …, P], R]`
                    self.infer_concatenate_tail(paramspec_expr)
                        .map(|tail| Parameters::concatenate(db, prefix_params, tail))
                        .unwrap_or_else(Parameters::unknown)
                };
                let signature = self
                    .finish_callable_signature(callable, Signature::new(parameters, return_type));
                return Type::single_callable(db, signature);
            }
        }

        // the marker indices the parser recorded are relative to the full argument list
        let shift = |index: Option<u32>| {
            index.map(|index| (index as usize).saturating_sub(receiver_offset))
        };
        let params: Vec<Parameter<'db>> = receiver_parameter()
            .into_iter()
            .chain(implicit_receiver)
            .chain(self.infer_parameter_spec_elements(
                args,
                shift(callable.parameter_slash()),
                shift(callable.parameter_star()),
                // basedpython: the modifiers are recorded against the written
                // parameters, so a method receiver taken out of `args` shifts
                // them the same way the separators are shifted
                |index| callable.parameter_modifiers(index + receiver_offset),
            ))
            .collect();
        let params = self.lower_callable_repeated_underscores(callable, receiver.is_some(), params);
        let parameters = self.written_parameters(args, params);
        let return_type = self.infer_type_expression(&callable.returns);
        let previous = self
            .inference_flags()
            .replace(InferenceFlags::CHECK_UNBOUND_TYPEVARS, false);
        let signature =
            self.finish_callable_signature(callable, Signature::new(parameters, return_type));
        let result = Type::single_callable(db, signature);
        self.inference_flags()
            .set(InferenceFlags::CHECK_UNBOUND_TYPEVARS, previous);
        result
    }

    /// basedpython: reports each parameter written after the parameter pack at `pack_index` of
    /// `callable` that can't be added to what the pack stands for, and returns whether there is
    /// none. what follows a pack is keyword-only: a positional argument would reach the pack's
    /// own positional parameters first, and a `**kwargs` would take the keywords it takes
    fn check_parameter_pack_suffix(
        &mut self,
        callable: &ast::ExprCallableType,
        pack_index: usize,
        suffix: &[ast::Expr],
        suffix_params: &[Parameter<'db>],
    ) -> bool {
        let mut is_valid = true;
        if let Some(slash) = callable.parameter_slash()
            && slash as usize > pack_index
        {
            is_valid = false;
            let at = suffix
                .get((slash as usize).saturating_sub(pack_index + 2))
                .map_or_else(|| callable.range(), Ranged::range);
            if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, at) {
                builder.into_diagnostic(
                    "A `/` marker cannot follow a parameter pack: the parameters after the pack are \
                     keyword-only",
                );
            }
        }
        for (element, parameter) in suffix.iter().zip(suffix_params) {
            let message = match parameter.kind() {
                ParameterKind::KeywordOnly { .. } => continue,
                ParameterKind::Variadic { .. } => {
                    "A `*args` parameter cannot follow a parameter pack, which takes the \
                     positional arguments"
                }
                ParameterKind::KeywordVariadic { .. } => {
                    "A `**kwargs` parameter cannot follow a parameter pack, which takes the \
                     keyword arguments its parameters don't"
                }
                ParameterKind::PositionalOnly { .. }
                | ParameterKind::PositionalOrKeyword { .. } => {
                    "A parameter after a parameter pack is keyword-only, so it needs a name"
                }
            };
            is_valid = false;
            if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, element) {
                builder.into_diagnostic(message);
            }
        }
        is_valid
    }

    /// basedpython: `signature`, the signature of `callable`, with what the callable type writes
    /// besides its parameters and return type: its `raises` clause and its return predicate
    fn finish_callable_signature(
        &mut self,
        callable: &ast::ExprCallableType,
        mut signature: Signature<'db>,
    ) -> Signature<'db> {
        if let Some(raises) = callable.raises() {
            // `raises ...` is the gradual set, as on a function
            let set = if raises.is_ellipsis_literal_expr() {
                self.store_expression_type(raises, Type::unknown());
                Type::unknown()
            } else {
                let set = self.infer_type_expression(raises);
                check_callable_raises_clause(&self.context, raises, set, signature.return_ty);
                set
            };
            signature.raises = SignatureRaises::Clause(set);
        }
        self.with_callable_narrowing_guard(callable, signature)
    }

    /// basedpython: `params`, the parameters of `callable`, under the names and kinds the
    /// lowering writes them with when they repeat `_` — the rule a `def`'s parameter list
    /// follows, so a call is checked against the `__call__` or method the transpiler
    /// declares. a shape the lowering refuses is reported, and its parameters are left
    /// as written
    /// basedpython: `signature`, the signature of `callable`, narrowing what its return
    /// predicate names — `(x: object) -> (x is int)` — the way a `def` whose return annotation
    /// is that predicate narrows it: the argument matched to a parameter of that name, and
    /// otherwise a place of that name in the calling scope
    fn with_callable_narrowing_guard(
        &self,
        callable: &ast::ExprCallableType,
        mut signature: Signature<'db>,
    ) -> Signature<'db> {
        if !self.is_basedpython_file() || !matches!(signature.return_ty, Type::TypeIs(_)) {
            return signature;
        }
        let Some(guard) = ruff_python_ast::helpers::predicate_guard(&callable.returns) else {
            return signature;
        };
        let (name, members) = guard.place_parts();
        let root_is_first_parameter = signature
            .parameters()
            .iter()
            .next()
            .and_then(Parameter::name)
            .is_some_and(|first| first == name);
        signature.narrowing_guards = Box::new([NarrowingGuard {
            name: name.clone(),
            members: members.into_iter().cloned().collect(),
            root_is_first_parameter,
            kind: NarrowingGuardKind::Predicate,
        }]);
        signature
    }

    fn lower_callable_repeated_underscores(
        &mut self,
        callable: &ast::ExprCallableType,
        method_receiver: bool,
        params: Vec<Parameter<'db>>,
    ) -> Vec<Parameter<'db>> {
        let slots = callable_parameter_slots(callable, method_receiver);
        let spelled: Vec<(ParameterSlot, &str)> = slots
            .iter()
            .map(|(slot, name)| (*slot, name.as_str()))
            .collect();
        let slash = self.program_environment().python_version(self.db()) >= PythonVersion::PY38;
        match lower_repeated_underscores(&spelled, method_receiver, None, |_| false, slash) {
            Some(Ok(lowering)) if spelled.len() == params.len() => {
                let source = source_text(self.db(), self.file());
                LoweredParameters::new(&lowering, &spelled, WrittenNames::new(source.as_str()))
                    .apply(params)
            }
            Some(Err(refusal)) => {
                // the slots are the receiver, then the written parameters. a method's
                // receiver is written as the first of them, an implicit one apart
                let written = refusal
                    .index()
                    .checked_sub(usize::from(callable.receiver.is_some()));
                let node = match written {
                    Some(index) => callable.args.get(index).map(ast::AnyNodeRef::from),
                    None => callable.receiver.as_deref().map(ast::AnyNodeRef::from),
                };
                if let Some(node) = node {
                    report_invalid_repeated_underscore(&self.context, node, &refusal);
                }
                params
            }
            Some(Ok(_)) | None => params,
        }
    }

    /// basedpython: the leading parameter an implicit receiver contributes — the
    /// `int` of `int.() -> str`. It is positional-only (it is passed by position
    /// when the callable is called directly) and marked as the receiver, which is
    /// what makes `x.fn()` and a trailing lambda's implicit member scope resolve
    /// against it.
    fn infer_receiver_parameter(
        &mut self,
        callable: &ast::ExprCallableType,
    ) -> Option<Parameter<'db>> {
        let receiver = callable.receiver.as_ref()?;
        let receiver_type = self.infer_type_expression(receiver);
        Some(
            Parameter::positional_only(None)
                .with_annotated_type(receiver_type)
                .with_receiver(),
        )
    }

    /// basedpython: builds the parameters of a *parameters spec* — the shared shape behind the
    /// callable arrow `(int, /, name: T, *args: U, **kwargs: V) -> R` and the parameter list a
    /// `ParamSpec` is specialized with, `A[(int, name: T)]`.
    ///
    /// `slash` and `star` are the marker positions the parser recorded on the enclosing node.
    /// Field encodings: a bare type is positional-only (it has no name to be passed by), `name: T`
    /// is `Named(Name, T)`, `*name: T` / `**name: T` are `Named(Starred(..), T)`, and the
    /// anonymous `*: T` / `**: T` are `Starred(T)` / `Starred(Starred(T))`.
    ///
    /// A positional field may instead unpack a variadic type — `(*Ts) -> R` and
    /// `(Unpack[Ts]) -> R` stand for the parameters `Ts` expands to, exactly as
    /// `Callable[[*Ts], R]` does.
    pub(super) fn infer_parameter_spec_elements(
        &mut self,
        elements: &[ast::Expr],
        slash: Option<usize>,
        star: Option<usize>,
        modifiers_at: impl Fn(usize) -> CallableParameterModifiers,
    ) -> Vec<Parameter<'db>> {
        let env = self.program_environment();
        let db = self.db();
        let mut params: Vec<Parameter<'db>> = Vec::with_capacity(elements.len());
        for (index, element) in elements.iter().enumerate() {
            let after_star = star.is_some_and(|star| index >= star);
            let before_slash = slash.is_some_and(|slash| index < slash);
            let name_or = |name: Option<&ast::ExprName>, default: &'static str| {
                name.map_or_else(|| Name::new_static(default), |name| name.id.clone())
            };
            let parameter = match ParameterField::of(element) {
                // `**kwargs: Unpack[TD]` unpacks the `TypedDict`'s keys into keyword parameters
                // exactly as it does on a `def`; a plain `**kwargs: T` types each keyword's value
                // instead
                ParameterField::KeywordVariadic { name, annotation } => {
                    self.infer_keyword_variadic_parameter(name_or(name, "kwargs"), annotation)
                }
                // `(**TD)` / `(**P)` contribute the `TypedDict`'s keys or the protocol's data
                // members as keyword parameters
                ParameterField::KeywordUnpack(operand) => {
                    let (ty, _) = self.infer_kwargs_annotation_type_expression(operand);
                    Parameter::keyword_variadic(Name::new_static("kwargs"))
                        .with_annotated_type(ty)
                        .with_unpacked_kwargs(db, env)
                }
                // `*args: *Ts` / `*args: Unpack[Ts]` — the annotation is the unpacked type the
                // variadic stands for, not the type of each argument
                ParameterField::Variadic { name, annotation } => {
                    let (ty, unpacks) = if is_top_star_marker(annotation) {
                        (self.infer_top_annotation(annotation), false)
                    } else {
                        self.infer_unpackable_type_expression(annotation)
                    };
                    let parameter =
                        Parameter::variadic(name_or(name, "args")).with_annotated_type(ty);
                    if unpacks {
                        parameter.with_starred_annotation()
                    } else {
                        parameter
                    }
                }
                ParameterField::Named { name, annotation } => {
                    let ty = self.infer_type_expression(annotation);
                    let name = name.id.clone();
                    let parameter = if after_star {
                        Parameter::keyword_only(name)
                    } else if before_slash {
                        Parameter::positional_only(Some(name))
                    } else {
                        Parameter::positional_or_keyword(name)
                    };
                    parameter.with_annotated_type(ty)
                }
                // a bare type has no name, so it can only be passed positionally — unless it
                // unpacks a variadic type, which contributes the parameters it expands to
                ParameterField::Unpack(_) | ParameterField::Positional(_) => {
                    let (ty, unpacks) = self.infer_unpackable_type_expression(element);
                    if unpacks {
                        Parameter::variadic(Name::new_static("args"))
                            .with_annotated_type(ty)
                            .with_starred_annotation()
                    } else {
                        Parameter::positional_only(None).with_annotated_type(ty)
                    }
                }
            };
            params.push(parameter);
        }
        // every element contributes exactly one parameter, so the modifiers the
        // parser recorded against the elements apply by position
        debug_assert_eq!(params.len(), elements.len());
        params
            .into_iter()
            .enumerate()
            .map(|(index, parameter)| parameter.with_modifiers(modifiers_at(index)))
            .collect()
    }

    /// Infers a type expression that is allowed to unpack a variadic type (`*Ts`, `Unpack[Ts]`,
    /// `*tuple[int, str]`), reporting whether it did.
    fn infer_unpackable_type_expression(&mut self, expression: &ast::Expr) -> (Type<'db>, bool) {
        let previously_in_valid_unpack_context = self
            .context
            .inference_flags
            .replace(InferenceFlags::IN_VALID_UNPACK_CONTEXT, true);
        let ty = self.infer_type_expression(expression);
        self.context.inference_flags.set(
            InferenceFlags::IN_VALID_UNPACK_CONTEXT,
            previously_in_valid_unpack_context,
        );
        let unpacks = self
            .type_expression_flags(expression)
            .contains(TypeExpressionFlags::UNPACK)
            && (matches!(ty, Type::TypeVar(typevar) if typevar.is_typevartuple(self.db()))
                || ty.exact_tuple_instance_spec(self.db()).is_some());
        (ty, unpacks)
    }

    /// basedpython: the type that `*` is by itself, as the annotation of a parameter: any value
    ///
    /// Within a subscript, `*` is an argument, which the subscript is the top materialization of.
    fn infer_top_annotation(&mut self, marker: &ast::Expr) -> Type<'db> {
        self.store_expression_type(marker, Type::object());
        Type::object()
    }

    /// basedpython: the `**name: annotation` parameter
    fn infer_keyword_variadic_parameter(
        &mut self,
        name: Name,
        annotation: &ast::Expr,
    ) -> Parameter<'db> {
        let (ty, unpacks) = if is_top_star_marker(annotation) {
            (self.infer_top_annotation(annotation), false)
        } else {
            self.infer_kwargs_annotation_type_expression(annotation)
        };
        let parameter = Parameter::keyword_variadic(name).with_annotated_type(ty);
        if unpacks {
            parameter.with_unpacked_kwargs(self.db(), self.program_environment())
        } else {
            parameter
        }
    }

    /// basedpython: the parameter that a `**=T` argument of a subscript stands for, or `None` if
    /// `argument` is not one
    pub(super) fn infer_keyword_rest(&mut self, argument: &ast::Expr) -> Option<Parameter<'db>> {
        let ParameterField::KeywordVariadic { annotation, .. } = ParameterField::of(argument)
        else {
            return None;
        };
        Some(self.infer_keyword_variadic_parameter(Name::new_static("kwargs"), annotation))
    }

    /// Infers a `**kwargs` annotation, reporting whether it was written as an `Unpack[...]`.
    /// The flag is what lets `Unpack` appear here at all, and it makes `Unpack[TD]` evaluate to
    /// `TD` itself rather than to an unpacked-tuple form.
    ///
    /// A callable arrow is reached from within an enclosing type expression, but its parameter
    /// annotations are top-level kwargs annotations in their own right — `Unpack` is as welcome
    /// in `(**kwargs: Unpack[TD]) -> R` as it is on the equivalent `def`. So the enclosing
    /// nesting is dropped for the annotation, leaving `Unpack`'s own no-nesting rule to apply
    /// to whatever it contains.
    fn infer_kwargs_annotation_type_expression(
        &mut self,
        expression: &ast::Expr,
    ) -> (Type<'db>, bool) {
        let previously_in_kwarg_annotation = self
            .context
            .inference_flags
            .replace(InferenceFlags::IN_KWARG_ANNOTATION, true);
        let previously_in_type_expression = self
            .context
            .inference_flags
            .replace(InferenceFlags::IN_TYPE_EXPRESSION, false);
        let previously_in_nested_type_expression = self
            .context
            .inference_flags
            .replace(InferenceFlags::IN_NESTED_TYPE_EXPRESSION, false);
        let ty = self.infer_type_expression(expression);
        self.context.inference_flags.set(
            InferenceFlags::IN_NESTED_TYPE_EXPRESSION,
            previously_in_nested_type_expression,
        );
        self.context.inference_flags.set(
            InferenceFlags::IN_TYPE_EXPRESSION,
            previously_in_type_expression,
        );
        self.context.inference_flags.set(
            InferenceFlags::IN_KWARG_ANNOTATION,
            previously_in_kwarg_annotation,
        );
        let unpacks = self
            .type_expression_flags(expression)
            .contains(TypeExpressionFlags::UNPACK);
        (ty, unpacks)
    }

    fn infer_eager_union_operand(&mut self, expr: &ast::Expr) -> InferredUnionOperand<'db> {
        // Overload resolution can share expression inference that also needs diagnostics.
        if self.expression_cache.is_some() || self.cycle_recovery.is_some() {
            return InferredUnionOperand {
                annotation: self.infer_type_expression(expr),
                runtime_value: None,
            };
        }

        let parent_flags = self.inference_flags();
        let operand = self.with_type_expression_context(|builder| match expr {
            ast::Expr::BinOp(binary) if binary.op == ast::Operator::BitOr => {
                // Entering a nested type expression can change how type arguments are interpreted.
                builder.infer_union_chain(binary, true, builder.inference_flags() == parent_flags)
            }
            ast::Expr::Name(name) if name.ctx.is_load() => {
                // A bare name has the same runtime value under either set of flags.
                let (value, definition) = builder.infer_type_expression_reference(expr);
                InferredUnionOperand {
                    annotation: builder
                        .infer_name_or_attribute_type_expression(value, definition, expr),
                    runtime_value: Some(value),
                }
            }
            _ => {
                let annotation = builder.infer_type_expression_no_store(expr);
                InferredUnionOperand {
                    annotation,
                    runtime_value: expr.is_none_literal_expr().then_some(annotation),
                }
            }
        });
        self.store_expression_type(expr, operand.annotation);
        operand
    }

    /// Check one `|` of an eager union against the runtime values of its operands, and return the
    /// value it evaluates to when `need_runtime_value` asks for it.
    fn check_union_operands(
        &mut self,
        binary: &ast::ExprBinOp,
        left: &InferredUnionOperand<'db>,
        right: &InferredUnionOperand<'db>,
        need_runtime_value: bool,
    ) -> Option<Type<'db>> {
        let mut speculative = self.speculate_without_diagnostics();
        let mut operand_value = |expr: &ast::Expr, value: Option<Type<'db>>| {
            value
                .filter(|_| speculative.cycle_recovery.is_none())
                .unwrap_or_else(|| speculative.infer_expression(expr, TypeContext::default()))
        };
        let left_value = operand_value(&binary.left, left.runtime_value);
        let right_value = operand_value(&binary.right, right.runtime_value);
        self.check_union_operator(binary, left_value, right_value);

        // Ordinary value inference can use the TypedDict on one side of `|` to infer
        // a dictionary literal on the other, even when the annotation is invalid.
        if need_runtime_value
            && speculative.cycle_recovery.is_none()
            && !binary.left.is_dict_expr()
            && !binary.right.is_dict_expr()
        {
            let value = speculative.infer_binary_expression_from_types(
                binary,
                left_value,
                right_value,
                TypeContext::default(),
            );
            speculative.cycle_recovery.is_none().then_some(value)
        } else {
            None
        }
    }

    fn check_union_operator(
        &self,
        binary: &ast::ExprBinOp,
        left_type_value: Type<'db>,
        right_type_value: Type<'db>,
    ) {
        let db = self.db();
        let env = self.program_environment();
        let dunder_fails = Type::try_call_bin_op(
            db,
            env,
            left_type_value,
            ast::Operator::BitOr,
            right_type_value,
        )
        .is_err();

        // As well as trying the normal dunder lookup,
        // we also check for the case where one of the operands is a class-literal type
        // or generic-alias type and the other is a string literal. The normal dunder lookup
        // fails to catch this error, since typeshed annotates `type.__(r)or__` as accepting `Any`.
        // ABCMeta and _ProtocolMeta inherit these operators unchanged. The typeshed
        // protocol fallback does not establish a custom operator either.
        let should_emit_error = if dunder_fails {
            true
        } else {
            let literal = match (left_type_value, right_type_value) {
                (Type::ClassLiteral(class), Type::LiteralValue(literal))
                | (Type::LiteralValue(literal), Type::ClassLiteral(class))
                    if matches!(
                        class
                            .inferred_metaclass(db)
                            .for_inheritance(db, env)
                            .to_class_type(db)
                            .and_then(|metaclass| metaclass.known(db)),
                        Some(KnownClass::Type | KnownClass::ABCMeta | KnownClass::ProtocolMeta)
                    ) =>
                {
                    Some(literal)
                }
                (Type::GenericAlias(_), Type::LiteralValue(literal))
                | (Type::LiteralValue(literal), Type::GenericAlias(_)) => Some(literal),
                _ => None,
            };
            literal.is_some_and(|literal| !literal.is_enum())
        };

        if should_emit_error
            && let Some(builder) = self.context.report_lint(&UNSUPPORTED_OPERATOR, binary)
        {
            let mut diagnostic = builder.into_diagnostic("Unsupported `|` operation");

            if left_type_value.is_equivalent_to(db, env, right_type_value) {
                diagnostic.set_primary_annotation_message(format_args!(
                    "Both operands have type `{}`",
                    left_type_value.display(db, env)
                ));
                diagnostic.set_concise_message(format_args!(
                    "Operator `|` is unsupported between \
                    two objects of type `{}`",
                    left_type_value.display(db, env)
                ));
            } else {
                for (operand, ty) in [
                    (&*binary.left, left_type_value),
                    (&*binary.right, right_type_value),
                ] {
                    diagnostic.annotate(
                        self.context
                            .secondary(operand)
                            .message(format_args!("Has type `{}`", ty.display(db, env))),
                    );
                }
                diagnostic.set_concise_message(format_args!(
                    "Operator `|` is unsupported between \
                    objects of type `{}` and `{}`",
                    left_type_value.display(db, env),
                    right_type_value.display(db, env)
                ));
            }

            match self.scope.scope(self.db()).kind() {
                ScopeKind::TypeAlias => diagnostic.info(
                    "A type alias scope is lazy but will be \
                    executed at runtime if the `__value__` property is \
                    accessed",
                ),
                ScopeKind::TypeParams => diagnostic.info(
                    "Type parameter scopes are lazy but may be \
                    executed at runtime if the `__bound__`, `__value__`
                    or `__constraints__` property of a type parameter is \
                    accessed",
                ),
                _ => {
                    let python_version = self.program_environment().python_version(db);

                    if python_version < PythonVersion::PY314 {
                        diagnostic.info(format_args!(
                            "All {}s are evaluated at \
                            runtime by default on Python <3.14",
                            self.type_expression_context()
                        ));
                        add_inferred_python_version_hint_to_diagnostic(
                            db,
                            self.file(),
                            &mut diagnostic,
                            "inferring types",
                        );
                        if binary.left.is_string_literal_expr()
                            || binary.right.is_string_literal_expr()
                        {
                            diagnostic.help(
                                "Put quotes around the whole union \
                                rather than just certain elements",
                            );
                        }
                    }
                }
            }
        }
    }

    /// basedpython: the tuple that `*=T` unpacks into the arguments of a subscript
    fn infer_written_run(&mut self, starred: &ast::ExprStarred) -> Type<'db> {
        // `**=T` gives fields to a keyword pack, which binds it, so one that is inferred by itself
        // has no pack to be given to
        if let ast::Expr::Starred(inner) = starred.value.as_ref()
            && !is_top_star_marker(&starred.value)
        {
            if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, starred) {
                builder.into_diagnostic(
                    "`**=` is only valid as an argument for a keyword-variadic pack",
                );
            }
            self.infer_type_expression(&inner.value);
            return Type::unknown();
        }
        self.store_type_expression_flags(ast::ExprRef::from(starred), TypeExpressionFlags::UNPACK);
        let element = self.infer_type_expression(&starred.value);
        Type::tuple(TupleType::new(
            self.db(),
            self.program_environment().program(self.db()),
            self.written_run(element),
        ))
    }

    fn infer_starred_type_expression(&mut self, starred: &ast::ExprStarred) -> Type<'db> {
        let env = self.program_environment();
        let db = self.db();
        let ast::ExprStarred {
            range: _,
            node_index: _,
            value,
            ctx: _,
            is_annotated,
        } = starred;

        // basedpython: `*=T` in a subscript is a run of any number of `T`
        if *is_annotated {
            return self.infer_written_run(starred);
        }

        // basedpython top-star marker `Starred(Name(""))` in nested position
        // (e.g. inside `int | *`) resolves to `Any`. the surrounding subscript
        // detects the marker and top-materializes the result, so contributing
        // `Any` here yields the desired top projection
        if self.is_basedpython_file()
            && let ast::Expr::Name(name) = value.as_ref()
            && name.id.is_empty()
            && matches!(name.ctx, ast::ExprContext::Invalid)
        {
            return Type::any();
        }

        self.store_type_expression_flags(ast::ExprRef::from(starred), TypeExpressionFlags::UNPACK);

        // basedpython: `**kwargs: **Kwargs` unpacks a keyword-variadic pack into the keyword
        // parameters, the way `*args: *Ts` unpacks a `TypeVarTuple` into the positional ones —
        // the star count follows the pack's declaration. the double star parses to
        // `Starred(Starred(_))`; the pack is named bare inside, so it needs the same allowance a
        // bare `ParamSpec` gets.
        //
        // a pack's own bound takes the same double star to bound the whole pack rather than
        // each field — `**Kwargs: **{"a": int}` — and the inner type expression there is the
        // shape the pack must have, not a pack reference
        if self.is_basedpython_file()
            && self
                .context
                .inference_flags
                .intersects(InferenceFlags::IN_KWARG_ANNOTATION | InferenceFlags::IN_PACK_BOUND)
            && let ast::Expr::Starred(inner) = value.as_ref()
        {
            let previously_allowed_paramspec = self
                .context
                .inference_flags
                .replace(InferenceFlags::ALLOW_PARAMSPEC_TYPE_EXPR, true);
            let pack_type = self.infer_type_expression(&inner.value);
            self.context.inference_flags.set(
                InferenceFlags::ALLOW_PARAMSPEC_TYPE_EXPR,
                previously_allowed_paramspec,
            );
            // a `ParamSpec` carries positional parameters as well, so `**kwargs` takes only
            // its keyword half — the same component python spells `P.kwargs`
            if let Type::TypeVar(typevar) = pack_type
                && typevar.is_paramspec(self.db())
                && self
                    .inference_flags()
                    .contains(InferenceFlags::IN_KWARG_ANNOTATION)
            {
                return Type::TypeVar(
                    typevar.with_paramspec_attr(self.db(), ParamSpecAttrKind::Kwargs),
                );
            }
            return pack_type;
        }

        // basedpython: `*args: *P` unpacks a `ParamSpec`'s positional parameters, the way
        // `**kwargs: **P` unpacks its keyword ones. the pack is named bare, so it needs the
        // same allowance the double-starred form gets — but only for a bare reference at the
        // top of the annotation, so a pack cannot leak into a nested type position
        let allow_bare_pack = self.is_basedpython_file()
            && self
                .inference_flags()
                .contains(InferenceFlags::IN_VARARG_ANNOTATION)
            && !self
                .inference_flags()
                .contains(InferenceFlags::IN_NESTED_TYPE_EXPRESSION)
            && matches!(value.as_ref(), ast::Expr::Name(_) | ast::Expr::Attribute(_));
        let previously_allowed_paramspec = self
            .context
            .inference_flags
            .replace(InferenceFlags::ALLOW_PARAMSPEC_TYPE_EXPR, allow_bare_pack);
        let previously_in_unpack_type_argument = self
            .context
            .inference_flags
            .replace(InferenceFlags::IN_UNPACK_TYPE_ARGUMENT, true);
        let starred_type = self.infer_type_expression(value).resolve_type_alias(db);
        self.context.inference_flags.set(
            InferenceFlags::IN_UNPACK_TYPE_ARGUMENT,
            previously_in_unpack_type_argument,
        );
        self.context.inference_flags.set(
            InferenceFlags::ALLOW_PARAMSPEC_TYPE_EXPR,
            previously_allowed_paramspec,
        );

        if allow_bare_pack
            && let Type::TypeVar(typevar) = starred_type
            && typevar.is_parameter_pack(self.db())
        {
            if typevar.is_paramspec(self.db()) {
                return Type::TypeVar(
                    typevar.with_paramspec_attr(self.db(), ParamSpecAttrKind::Args),
                );
            }
            // a keyword-variadic pack has no positional half to take
            self.store_type_expression_flags(
                ast::ExprRef::from(starred),
                TypeExpressionFlags::INVALID_UNPACK,
            );
            if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, starred) {
                diagnostic::add_type_expression_reference_link(builder.into_diagnostic(
                    format_args!(
                        "Keyword-variadic pack `{}` has no positional parameters to unpack",
                        typevar.name(self.db())
                    ),
                ));
            }
            return Type::homogeneous_tuple(self.db(), env, Type::unknown());
        }

        if let Some(target) = unpack_target(self.db(), starred_type) {
            target
        } else if starred_type == Type::any() && self.gradual_reading().is_explicit() {
            // `*dynamic` is a run of gradual elements whose number is gradual too
            Type::homogeneous_tuple(db, env, starred_type)
        } else {
            self.store_type_expression_flags(
                ast::ExprRef::from(starred),
                TypeExpressionFlags::INVALID_UNPACK,
            );
            if !starred_type.is_unknown()
                && let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, starred)
            {
                diagnostic::add_type_expression_reference_link(
                    builder.into_diagnostic("`*` can only unpack a tuple type or `TypeVarTuple`"),
                );
            }
            Type::homogeneous_tuple(db, self.program_environment(), Type::unknown())
        }
    }

    pub(super) fn infer_subscript_type_expression_no_store(
        &mut self,
        subscript: &ast::ExprSubscript,
        slice: &ast::Expr,
        value_ty: Type<'db>,
        definition: Option<Definition<'db>>,
    ) -> Type<'db> {
        let env = self.program_environment();
        // basedpython: track `ty_extensions.Top` / `Bottom` appearing in nested
        // type-position inside this subscript's slice. the Name/Attribute arms
        // set `slice_materialization` when they encounter one; on exit the
        // materialization is applied to the result of this subscript
        let (prev_slice_flag, prev_slice_materialization) = if self.is_basedpython_file() {
            let prev_flag = self
                .context
                .inference_flags
                .replace(InferenceFlags::IN_SUBSCRIPT_SLICE, true);
            let prev_mat = self.slice_materialization.take();
            (Some(prev_flag), prev_mat)
        } else {
            (None, None)
        };

        // basedpython: the right-hand side of `Alias = dict[str, F]` reads its type arguments as
        // deferred, as the value `dict[str, F]` does (see `infer_subscript_load`). the type a test
        // or a cast checks for is read where it is written
        let defer = self.is_basedpython_file()
            && !self.is_deferred()
            && self
                .inference_flags()
                .contains(InferenceFlags::IN_TYPE_ALIAS)
            && crate::types::subscript::defers_type_arguments(self.db(), value_ty);
        let was_in_class_object_type = std::mem::replace(&mut self.in_class_object_type, false);
        let outer_holes = self.type_holes;
        if outer_holes == TypeHoles::Binding {
            self.type_holes = TypeHoles::Given;
        }
        let previous_states = defer.then(|| {
            let evaluated = self.replace_deferred_state(DeferredExpressionState::Deferred);
            let previous_evaluation = self.specialization_evaluation_state.replace(evaluated);
            (evaluated, previous_evaluation)
        });
        let result = self
            .infer_subscript_type_expression_no_store_inner(subscript, slice, value_ty, definition);
        self.in_class_object_type = was_in_class_object_type;
        self.type_holes = outer_holes;
        if let Some((evaluated, previous_evaluation)) = previous_states {
            self.deferred_state = evaluated;
            self.specialization_evaluation_state = previous_evaluation;
        }

        if let Some(prev_flag) = prev_slice_flag {
            let kind = self.slice_materialization.take();
            self.slice_materialization = prev_slice_materialization;
            self.context
                .inference_flags
                .set(InferenceFlags::IN_SUBSCRIPT_SLICE, prev_flag);
            let result = match kind {
                Some(crate::types::MaterializationKind::Top) => {
                    result.top_materialization(self.db(), env)
                }
                Some(crate::types::MaterializationKind::Bottom) => {
                    result.bottom_materialization(self.db(), env)
                }
                None => result,
            };
            // `X[..., *, ...]` is `Top[X[..., Any, ...]]`: each marker reads as `Any`, and the
            // subscript it belongs to is top-materialized. which markers belong to this
            // subscript is decided by the same helper the transpiler lowers them with
            if !top_star_marker_ranges_in_slice(slice).is_empty() {
                return result.top_materialization(self.db(), env);
            }
            return result;
        }
        result
    }

    fn infer_subscript_type_expression_no_store_inner(
        &mut self,
        subscript: &ast::ExprSubscript,
        slice: &ast::Expr,
        value_ty: Type<'db>,
        definition: Option<Definition<'db>>,
    ) -> Type<'db> {
        let env = self.program_environment();
        // basedpython use-site variance also fires here — the annotation
        // expression path enters `infer_subscript_type_expression_no_store`
        // directly for `list[in T]` / `Container[out T]` annotations on
        // assignments, dropping into the regular subscript path without ever
        // visiting `infer_type_expression`.
        if self.is_basedpython_file()
            && let Some(slice_elements) = use_site_variance_slice_elements(slice)
        {
            return resolve_use_site_variance(self.db(), env, value_ty, &slice_elements, |elt| {
                self.infer_type_expression(elt)
            });
        }
        // basedpython: `F[bool]` where `F` is a `type def` applies the type
        // function — its body is executed and the result is the type
        if let Type::FunctionLiteral(function) = value_ty
            && function.has_known_decorator(self.db(), FunctionDecorators::TYPE_FN)
        {
            return self.infer_type_fn_application(subscript, slice, function);
        }
        let db = self.db();
        let assignment =
            definition.and_then(|definition| type_expression_assignment(db, definition));
        let alias_reference =
            self.legacy_type_alias_reference(value_ty, assignment, &subscript.value);
        if let LegacyTypeAliasReference::Alias(alias, parameters) = alias_reference
            && (parameters.is_some() || !alias.is_dynamic())
        {
            return self.infer_explicit_callable_specialization(
                subscript,
                alias,
                parameters,
                &|arguments| {
                    let specialization = parameters
                        .map(|params| params.specialize_partial(db, arguments.iter().copied()));
                    alias.apply_optional_specialization(db, specialization)
                },
            );
        }
        let definition = assignment.map(|assignment| assignment.definition);
        if matches!(alias_reference, LegacyTypeAliasReference::Invalid)
            || self.reject_non_alias_reference(value_ty, definition, &subscript.value)
        {
            if !self.in_string_annotation() {
                self.infer_expression(slice, TypeContext::default());
            }
            return Type::unknown();
        }
        // In annotations, the builtin classes `type` and `tuple` share their subscript
        // handlers with `typing.Type` and `typing.Tuple`. Use the special forms as
        // dispatch keys so each equivalent pair of bindings is checked once.
        let annotation_operand =
            |ty: Type<'db>| match ty.as_class_literal().and_then(|class| class.known(db)) {
                Some(KnownClass::Type) => Type::SpecialForm(SpecialFormType::Type),
                Some(KnownClass::Tuple) => Type::SpecialForm(SpecialFormType::Tuple),
                _ => ty,
            };
        match value_ty {
            Type::Union(union) => {
                // Deduplicate by dispatch key. Rebuilding the union could discard a valid
                // operand based on the runtime type of its special form.
                let operands = union
                    .elements(db)
                    .iter()
                    .copied()
                    .map(annotation_operand)
                    .unique();
                self.infer_union_subscript_type_expression(subscript, union, operands)
            }
            _ => self.infer_subscript_type_expression(subscript, annotation_operand(value_ty)),
        }
    }

    /// basedpython: evaluates an application of a `type def`, whose arguments are type
    /// expressions.
    fn infer_type_fn_application(
        &mut self,
        subscript: &ast::ExprSubscript,
        slice: &ast::Expr,
        function: FunctionType<'db>,
    ) -> Type<'db> {
        let env = self.program_environment();
        let db = self.db();
        let elements = match slice {
            ast::Expr::Tuple(tuple) if !tuple.parenthesized => &*tuple.elts,
            single => std::slice::from_ref(single),
        };
        let mut given = TupleSpecBuilder::with_capacity(elements.len());
        let previously_in_valid_unpack_context = self
            .context
            .inference_flags
            .replace(InferenceFlags::IN_VALID_UNPACK_CONTEXT, true);
        for element in elements {
            let argument = self.infer_type_expression(element);
            let is_unpack = self
                .type_expression_flags(element)
                .contains(TypeExpressionFlags::UNPACK);
            // `F[*tuple[int, str]]` is `F[int, str]`
            if is_unpack && let Some(unpacked) = argument.exact_tuple_instance_spec(db) {
                given = given.concat(db, env, self.gradual_reading(), &unpacked);
            } else if is_unpack
                && let Type::TypeVar(typevar) = argument
                && typevar.is_typevartuple(db)
            {
                given = given.concat_variadic_typevar(db, env, self.gradual_reading(), typevar);
            } else {
                given.push(argument);
            }
        }
        self.context.inference_flags.set(
            InferenceFlags::IN_VALID_UNPACK_CONTEXT,
            previously_in_valid_unpack_context,
        );

        // arguments that do not fit are reported without running the body, and can be before they
        // are known: an argument that is a type parameter has a bound of its own
        let arguments = match bind_type_arguments(db, env, function, &given.build()) {
            Ok(arguments) => arguments,
            Err(
                TypeArgumentsError::DoNotFit(message) | TypeArgumentsError::OutOfBounds(message),
            ) => {
                if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, subscript) {
                    builder.into_diagnostic(message);
                }
                return Type::unknown();
            }
        };

        // `F[T]` in a generic function is only known once `T` is. it is evaluated where the
        // function is specialized
        if DeferredType::is_deferred(db, env, &arguments) {
            let operands = std::iter::once(Type::FunctionLiteral(function))
                .chain(arguments)
                .collect();
            return DeferredType::build(db, env, &DeferredOperation::TypeFn, operands);
        }

        let interned = TypeFnArguments::new(db, arguments.clone());
        let message = match evaluate_type_fn(db, function, interned) {
            TypeFnOutcome::Type(ty) => return *ty,
            TypeFnOutcome::TypeError(message) => message.clone(),
            TypeFnOutcome::Failed(message) | TypeFnOutcome::Refused(message) => {
                not_evaluated(db, function, message)
            }
        };
        if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, subscript) {
            builder.into_diagnostic(message);
        }
        unevaluated_type(db, function, &arguments)
    }

    /// Infer the type of a string type expression.
    /// basedpython: an f-string in a type position, read as the set of strings
    /// its pattern produces.
    ///
    /// each interpolation is a type expression of its own — `f"v{int}"` has the
    /// `int` *instance* in its hole, not `type[int]` — and each holds a place
    /// that `str()` fills. a conversion or a format spec would change what fills
    /// it, so both are rejected rather than quietly ignored.
    fn infer_template_literal_type_expression(&mut self, fstring: &ast::ExprFString) -> Type<'db> {
        let mut parts: Vec<TemplatePart<'db>> = Vec::new();
        for part in &fstring.value {
            match part {
                ast::FStringPartRef::Literal(literal) => {
                    parts.push(TemplatePart::Text(CompactString::new(&literal.value)));
                }
                ast::FStringPartRef::FString(nested) => {
                    for element in &nested.elements {
                        match element {
                            ast::InterpolatedStringElement::Literal(literal) => {
                                parts.push(TemplatePart::Text(CompactString::new(&literal.value)));
                            }
                            ast::InterpolatedStringElement::Interpolation(interpolation) => {
                                let hole = self.infer_type_expression(&interpolation.expression);
                                if interpolation.debug_text.is_some()
                                    || !interpolation.conversion.is_none()
                                    || interpolation.format_spec.is_some()
                                {
                                    self.report_invalid_type_expression(
                                        interpolation,
                                        format_args!(
                                            "A hole in a template literal type cannot have \
                                            a conversion or a format specifier"
                                        ),
                                    );
                                    parts.push(TemplatePart::Hole(Type::unknown()));
                                } else {
                                    parts.push(TemplatePart::Hole(hole));
                                }
                            }
                        }
                    }
                }
            }
        }
        let ty = TemplateLiteralType::from_parts(
            self.db(),
            self.program_environment(),
            parts,
            Promotable::No,
        );
        self.context.record_written_type(WrittenType {
            range: fstring.range(),
            written: Written::TemplateLiteral(
                finite_string_set(self.db(), ty).map(Vec::into_boxed_slice),
            ),
        });
        ty
    }

    pub(super) fn infer_string_type_expression(
        &mut self,
        string: &ast::ExprStringLiteral,
    ) -> Type<'db> {
        // basedpython: string in type position is `Literal[<str>]`, not a forward ref
        if self.is_basedpython_file() {
            let value = string.value.to_str();
            return Type::string_literal(self.db(), value);
        }
        match parse_string_annotation(&self.context, self.inference_flags(), string) {
            Some(parsed) => {
                self.string_annotations
                    .insert(ruff_python_ast::ExprRef::StringLiteral(string).into());
                // String annotations are always evaluated in the deferred context.
                let parsed_expr = parsed.expr();
                let string_was_nested = self
                    .inference_flags()
                    .contains(InferenceFlags::IN_NESTED_TYPE_EXPRESSION);
                let previously_in_type_expression = self
                    .context
                    .inference_flags
                    .replace(InferenceFlags::IN_TYPE_EXPRESSION, false);
                let previously_in_nested_type_expression = self
                    .context
                    .inference_flags
                    .replace(InferenceFlags::IN_NESTED_TYPE_EXPRESSION, string_was_nested);
                let ty = self.infer_type_expression_with_state(
                    parsed_expr,
                    DeferredExpressionState::InStringAnnotation(
                        self.enclosing_node_key(string.into()),
                    ),
                );
                self.context.inference_flags.set(
                    InferenceFlags::IN_NESTED_TYPE_EXPRESSION,
                    previously_in_nested_type_expression,
                );
                self.context.inference_flags.set(
                    InferenceFlags::IN_TYPE_EXPRESSION,
                    previously_in_type_expression,
                );
                let parsed_flags = self.type_expression_flags(parsed_expr);
                if !parsed_flags.is_empty() {
                    self.store_type_expression_flags(
                        ruff_python_ast::ExprRef::StringLiteral(string),
                        parsed_flags,
                    );
                }
                ty
            }
            None => Type::unknown(),
        }
    }

    /// Infer the element types of a fixed-length tuple type, splicing each unpacked
    /// element (`*T` or `Unpack[T]`) into the result rather than nesting it as a
    /// single field.
    ///
    /// `specialization` says the elements came from a `tuple[...]` subscript, whose
    /// `...` element has its own misuse message. A basedpython parenthesized tuple
    /// type passes `false`: there `...` is rejected by the element's own inference,
    /// and the `tuple`-specific wording would be wrong. `report_at` anchors the
    /// diagnostics that apply to both forms.
    fn infer_fixed_tuple_elements<'a>(
        &mut self,
        elements: impl IntoIterator<Item = &'a ast::Expr>,
        report_at: TextRange,
        specialization: bool,
    ) -> TupleSpec<'db> {
        let env = self.program_environment();
        let reading = self.gradual_reading();
        let mut element_types = TupleSpecBuilder::with_capacity(0);
        let mut first_unpacked_variadic_tuple = None;

        for element in elements {
            if specialization && element.is_ellipsis_literal_expr() {
                if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, element) {
                    let mut diagnostic = builder.into_diagnostic("Invalid `tuple` specialization");
                    diagnostic.set_primary_annotation_message(
                        "`...` can only be used as the second element \
                                in a two-element `tuple` specialization",
                    );
                }
                self.store_expression_type(element, Type::unknown());
                element_types.push(Type::unknown());
                continue;
            }
            let previously_in_valid_unpack_context = self
                .context
                .inference_flags
                .replace(InferenceFlags::IN_VALID_UNPACK_CONTEXT, true);
            let element_ty = self.infer_type_expression(element);
            self.context.inference_flags.set(
                InferenceFlags::IN_VALID_UNPACK_CONTEXT,
                previously_in_valid_unpack_context,
            );
            // Determine if this element unpacks a tuple: either `*expr` or `Unpack[expr]`. a
            // basedpython top-star marker is a `Starred` too, but it is the element `Any`
            let is_unpack = (element.is_starred_expr() && !is_top_star_marker(element))
                || matches!(
                    element,
                    ast::Expr::Subscript(ast::ExprSubscript { value, .. })
                        if is_unpack_form(self.expression_type(value))
                );

            if is_unpack {
                let mut report_too_many_unpacked_tuples = || {
                    // read explicitly, a tuple holds any number of runs, in order
                    if reading.is_explicit() {
                        return;
                    }
                    if let Some(first_unpacked_variadic_tuple) = first_unpacked_variadic_tuple {
                        if let Some(builder) =
                            self.context.report_lint(&INVALID_TYPE_FORM, report_at)
                        {
                            let mut diagnostic = builder.into_diagnostic(
                                "Multiple unpacked variadic tuples \
                                            are not allowed in a `tuple` specialization",
                            );
                            diagnostic.annotate(
                                self.context
                                    .secondary(first_unpacked_variadic_tuple)
                                    .message("First unpacked variadic tuple"),
                            );
                            diagnostic.annotate(
                                self.context
                                    .secondary(element)
                                    .message("Later unpacked variadic tuple"),
                            );
                        }
                    } else {
                        first_unpacked_variadic_tuple = Some(element);
                    }
                };

                if let Some(inner_tuple) = element_ty.exact_tuple_instance_spec(self.db()) {
                    element_types = element_types.concat(self.db(), env, reading, &inner_tuple);

                    if inner_tuple.is_variadic() {
                        report_too_many_unpacked_tuples();
                    }
                } else if let Type::TypeVar(typevar) = element_ty
                    && typevar.is_typevartuple(self.db())
                {
                    report_too_many_unpacked_tuples();
                    element_types =
                        element_types.concat_variadic_typevar(self.db(), env, reading, typevar);
                } else {
                    // TODO: emit a diagnostic
                }
            } else if self
                .type_expression_flags(element)
                .contains(TypeExpressionFlags::INVALID_BARE_TYPE_VAR_TUPLE)
            {
                // Do not count recovery as another explicit unpack.
                element_types = element_types.concat(
                    self.db(),
                    env,
                    reading,
                    &TupleSpec::homogeneous(Type::unknown()),
                );
            } else {
                element_types.push(element_ty);
            }
        }

        element_types.build()
    }

    /// Return the type represented by a `tuple[]` expression in a type annotation.
    ///
    /// This method assumes that a type has already been inferred and stored for the `value`
    /// of the subscript passed in.
    ///
    /// Recovers a bare `TypeVarTuple` as `*tuple[Unknown, ...]`, preserving surrounding elements.
    /// An enclosing `tuple[tuple[Ts]]` still has exactly one element.
    pub(super) fn infer_tuple_type_expression(
        &mut self,
        tuple: &ast::ExprSubscript,
    ) -> TupleType<'db> {
        let db = self.db();
        let env = self.program_environment();
        match &*tuple.slice {
            ast::Expr::Tuple(elements) => {
                if let [element, ellipsis @ ast::Expr::EllipsisLiteral(_)] = &*elements.elts {
                    self.infer_expression(ellipsis, TypeContext::default());
                    self.report_lone_ellipsis(element, ellipsis);
                    let previously_in_valid_unpack_context = self
                        .context
                        .inference_flags
                        .replace(InferenceFlags::IN_VALID_UNPACK_CONTEXT, true);
                    let element_ty = self.infer_type_expression(element);
                    self.context.inference_flags.set(
                        InferenceFlags::IN_VALID_UNPACK_CONTEXT,
                        previously_in_valid_unpack_context,
                    );
                    if self
                        .type_expression_flags(element)
                        .contains(TypeExpressionFlags::UNPACK)
                        && let Some(builder) =
                            self.context.report_lint(&INVALID_TYPE_FORM, ellipsis)
                    {
                        let mut diagnostic =
                            builder.into_diagnostic("Invalid `tuple` specialization");
                        diagnostic.set_primary_annotation_message(
                            "`...` cannot be used after an unpacked element",
                        );
                    }
                    let result = TupleType::homogeneous(db, env, element_ty);
                    self.store_expression_type(&tuple.slice, Type::tuple(result));
                    return result;
                }

                let element_types = self.infer_fixed_tuple_elements(
                    elements,
                    tuple.range(),
                    /* specialization = */ true,
                );

                let ty = TupleType::new(self.db(), env.program(self.db()), element_types);

                // Here, we store the type for the inner `int, str` tuple-expression,
                // while the type for the outer `tuple[int, str]` slice-expression is
                // stored in the surrounding `infer_type_expression` call:
                self.store_expression_type(&tuple.slice, Type::tuple(ty));

                ty
            }
            single_element => {
                if single_element.is_ellipsis_literal_expr() {
                    if let Some(builder) =
                        self.context.report_lint(&INVALID_TYPE_FORM, single_element)
                    {
                        let mut diagnostic =
                            builder.into_diagnostic("Invalid `tuple` specialization");
                        diagnostic.set_primary_annotation_message(
                            "`...` can only be used as the second element \
                                in a two-element `tuple` specialization",
                        );
                    }
                    self.store_expression_type(single_element, Type::unknown());
                    return TupleType::heterogeneous(db, env, [Type::unknown()]);
                }
                let previously_in_valid_unpack_context = self
                    .context
                    .inference_flags
                    .replace(InferenceFlags::IN_VALID_UNPACK_CONTEXT, true);
                let single_element_ty = self.infer_type_expression(single_element);
                self.context.inference_flags.set(
                    InferenceFlags::IN_VALID_UNPACK_CONTEXT,
                    previously_in_valid_unpack_context,
                );
                if self
                    .type_expression_flags(single_element)
                    .contains(TypeExpressionFlags::INVALID_BARE_TYPE_VAR_TUPLE)
                {
                    return TupleType::homogeneous(db, env, Type::unknown());
                }
                let single_element_is_unpack = (single_element.is_starred_expr()
                    && !is_top_star_marker(single_element))
                    || matches!(
                        single_element,
                        ast::Expr::Subscript(ast::ExprSubscript { value, .. })
                            if is_unpack_form(self.expression_type(value))
                    );
                if single_element_is_unpack {
                    if let Some(inner_tuple) =
                        single_element_ty.exact_tuple_instance_spec(self.db())
                    {
                        return TupleType::new(db, env.program(db), inner_tuple);
                    } else if let Type::TypeVar(typevar) = single_element_ty
                        && typevar.is_typevartuple(self.db())
                    {
                        return TupleType::unpacked_typevartuple(db, env, typevar);
                    }
                }
                TupleType::heterogeneous(db, env, [single_element_ty])
            }
        }
    }

    /// Given the slice of a `type[]` annotation, return the type that the annotation represents
    fn infer_subclass_of_type_expression(&mut self, slice: &ast::Expr) -> Type<'db> {
        let db = self.db();
        let env = self.program_environment();
        let invalid_type_argument = |builder: &Self, slice: &ast::Expr| {
            builder.report_invalid_type_expression(
                slice,
                "The argument to `type[]` must be a class object type",
            );
            SubclassOfType::subclass_of_unknown()
        };

        let subclass_of_type_argument = |builder: &Self, slice: &ast::Expr, slice_ty: Type<'db>| {
            let slice_ty = slice_ty.resolve_type_alias(db);
            let slice_ty = match slice_ty {
                Type::Union(union) if union.has_aliases(builder.db()) => {
                    union.expand_aliases(db, env)
                }
                _ => slice_ty,
            };
            SubclassOfType::try_from_instance(db, env, slice_ty).unwrap_or_else(|unsupported| {
                match unsupported {
                    Type::Callable(_) => invalid_type_argument(builder, slice),
                    _ => todo_type!("unsupported type[X] special form"),
                }
            })
        };

        let infer_type_argument = |builder: &mut Self, slice: &ast::Expr| {
            let was_in_class_object_type =
                std::mem::replace(&mut builder.in_class_object_type, true);
            let slice_ty = builder.infer_type_expression(slice);
            builder.in_class_object_type = was_in_class_object_type;
            subclass_of_type_argument(builder, slice, slice_ty)
        };

        // basedpython: `type[final C]` is the class object `C` itself, never a subclass of it.
        // a `literal` class object is no form: a class is not a literal value
        if let Some((modifier, inner)) = type_modifier_marker(slice) {
            let ty = match modifier {
                TypeModifier::Final => {
                    let subclass_of = self.infer_subclass_of_type_expression(inner);
                    RestrictedType::from_type_expression(db, env, modifier, subclass_of)
                }
                TypeModifier::Literal => {
                    self.infer_type_expression(inner);
                    self.report_invalid_type_expression(
                        slice,
                        "`literal` cannot be applied to a class in `type[...]`",
                    );
                    Type::unknown()
                }
            };
            self.store_expression_type(slice, ty);
            return ty;
        }

        match slice {
            ast::Expr::Name(_) | ast::Expr::Attribute(_) | ast::Expr::StringLiteral(_) => {
                infer_type_argument(self, slice)
            }
            // basedpython `type[*]`: the marker reads as `Any`
            ast::Expr::Starred(_) if is_top_star_marker(slice) => infer_type_argument(self, slice),
            ast::Expr::BinOp(binary)
                if matches!(binary.op, ast::Operator::BitOr | ast::Operator::BitAnd) =>
            {
                infer_type_argument(self, slice)
            }
            ast::Expr::Tuple(_) => {
                if !self.in_string_annotation() {
                    self.infer_expression(slice, TypeContext::default());
                }
                if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, slice) {
                    builder.into_diagnostic("type[...] must have exactly one type argument");
                }
                Type::unknown()
            }
            ast::Expr::NoneLiteral(_) => {
                self.infer_expression(slice, TypeContext::default());
                KnownClass::NoneType.to_subclass_of(db, env)
            }
            ast::Expr::Subscript(ast::ExprSubscript { value, .. }) if !is_dotted_name(value) => {
                infer_type_argument(self, slice)
            }
            ast::Expr::Subscript(
                subscript @ ast::ExprSubscript {
                    value,
                    slice: parameters,
                    ..
                },
            ) => {
                let parameters_ty = match self.infer_expression(value, TypeContext::default()) {
                    Type::SpecialForm(SpecialFormType::Union) => match &**parameters {
                        ast::Expr::Tuple(tuple) => {
                            let ty = UnionType::from_elements_leave_aliases(
                                db,
                                env,
                                tuple
                                    .iter()
                                    .map(|element| self.infer_subclass_of_type_expression(element)),
                            );
                            self.store_expression_type(parameters, ty);
                            ty
                        }
                        _ => self.infer_subclass_of_type_expression(parameters),
                    },
                    value_ty @ Type::ClassLiteral(class_literal) => {
                        if class_literal.is_tuple(self.db()) {
                            let class_type = self
                                .infer_tuple_type_expression(subscript)
                                .to_class_type(self.db());
                            SubclassOfType::from(db, env, class_type)
                        } else {
                            match class_literal.generic_context(db) {
                                Some(generic_context) => {
                                    let specialize = &|types: &[Option<Type<'db>>]| {
                                        let class = class_literal.apply_specialization(db, |_| {
                                            generic_context
                                                .specialize_partial(db, types.iter().copied())
                                        });
                                        if class_literal.is_protocol(db) {
                                            match Type::instance(db, env, class) {
                                                Type::ProtocolInstance(protocol) => {
                                                    SubclassOfType::from_protocol(protocol)
                                                }
                                                _ => SubclassOfType::from(db, env, class),
                                            }
                                        } else {
                                            SubclassOfType::from(db, env, class)
                                        }
                                    };
                                    self.infer_explicit_callable_specialization(
                                        subscript,
                                        value_ty,
                                        Some(generic_context),
                                        specialize,
                                    )
                                }
                                None => {
                                    if !self.in_string_annotation() {
                                        self.infer_expression(parameters, TypeContext::default());
                                    }
                                    self.report_invalid_type_expression(
                                        subscript,
                                        format_args!(
                                            "Non-generic class `{}` cannot be specialized in a type expression",
                                            class_literal.name(db)
                                        ),
                                    );
                                    Type::unknown()
                                }
                            }
                        }
                    }
                    Type::SpecialForm(
                        special_form @ (SpecialFormType::TypingCallable
                        | SpecialFormType::CollectionsAbcCallable),
                    ) => {
                        self.infer_parameterized_special_form_type_expression(
                            subscript,
                            special_form,
                        );
                        invalid_type_argument(self, slice)
                    }
                    value_ty @ (Type::SpecialForm(
                        SpecialFormType::Top
                        | SpecialFormType::Bottom
                        | SpecialFormType::Annotated
                        | SpecialFormType::Intersection,
                    )
                    | Type::KnownInstance(_)
                    | Type::GenericAlias(_)
                    | Type::Callable(_)) => {
                        let slice_ty = self.infer_subscript_type_expression(subscript, value_ty);
                        subclass_of_type_argument(self, slice, slice_ty)
                    }
                    _ => {
                        self.infer_type_expression(parameters);
                        todo_type!("unsupported nested subscript in type[X]")
                    }
                };
                self.store_expression_type(slice, parameters_ty);
                parameters_ty
            }
            _ => {
                self.infer_type_expression(slice);
                todo_type!("unsupported type[X] special form")
            }
        }
    }

    /// Infer the type of an explicitly specialized generic legacy type alias.
    pub(crate) fn infer_explicit_type_alias_specialization(
        &mut self,
        subscript: &ast::ExprSubscript,
        mut value_ty: Type<'db>,
        in_type_expression: bool,
    ) -> Type<'db> {
        let env = self.program_environment();
        let db = self.db();

        if let Type::KnownInstance(KnownInstanceType::TypeVar(typevar)) = value_ty
            && let Some(definition) = typevar.definition(db)
        {
            value_ty = value_ty.apply_type_mapping(
                db,
                env,
                &TypeMapping::BindLegacyTypevars(BindingContext::Definition(definition)),
                TypeContext::default(),
            );
        }

        let mut variables = FxOrderSet::default();
        value_ty.find_legacy_typevars(db, env, None, &mut variables);
        let generic_context = GenericContext::try_from_typevar_instances(db, env, variables);

        let scope_id = self.scope();
        let current_typevar_binding_context = self.typevar_binding_context;
        let current_inference_flags = self.inference_flags();

        let specialize = &|types: &[Option<Type<'db>>]| {
            let specialized = generic_context.map_or(value_ty, |context| {
                value_ty
                    .apply_specialization(db, context.specialize_partial(db, types.iter().copied()))
            });

            if in_type_expression {
                specialized
                    .in_type_expression(
                        db,
                        scope_id,
                        current_typevar_binding_context,
                        current_inference_flags,
                    )
                    .unwrap_or_else(|_| Type::unknown())
            } else {
                specialized
            }
        };

        self.infer_explicit_callable_specialization(
            subscript,
            value_ty,
            generic_context,
            specialize,
        )
    }

    /// basedpython: infer the decorator of a decorated type `@meta T`.
    ///
    /// It is metadata, not a type — the same thing `Annotated`'s trailing arguments
    /// are — so it is inferred as the ordinary value expression it is, and outside
    /// any type alias the decoration itself may sit in.
    pub(super) fn infer_type_decoration_metadata(&mut self, decorator: &ast::Expr) {
        let previously_in_type_alias = self
            .context
            .inference_flags
            .replace(InferenceFlags::IN_TYPE_ALIAS, false);
        self.infer_expression(decorator, TypeContext::default());
        self.context
            .inference_flags
            .set(InferenceFlags::IN_TYPE_ALIAS, previously_in_type_alias);
    }

    fn infer_subscript_type_expression(
        &mut self,
        subscript: &ast::ExprSubscript,
        value_ty: Type<'db>,
    ) -> Type<'db> {
        let db = self.db();
        let env = self.program_environment();
        let ast::ExprSubscript {
            range: _,
            node_index: _,
            value: _,
            slice,
            ctx: _,
            is_typeof: _,
            is_type_decoration: _,
        } = subscript;

        // basedpython use-site variance: catch here too — this is the
        // central subscript type-expression resolver, reached from both the
        // annotation-expression and type-expression entry points. Without
        // this check, variable-annotation forms like `x: list[out int]`
        // would fall through to ordinary subscript inference and lose the
        // projection.
        if self.is_basedpython_file()
            && let Some(slice_elements) = use_site_variance_slice_elements(slice)
        {
            return resolve_use_site_variance(self.db(), env, value_ty, &slice_elements, |elt| {
                self.infer_type_expression(elt)
            });
        }
        let mut report_invalid_type_form = |error: InvalidTypeExpression<'db>| {
            if !self.in_string_annotation() {
                self.infer_expression(slice, TypeContext::default());
            }
            if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, subscript) {
                builder.into_diagnostic(error.reason(db, env, self.inference_flags()));
            }
            Type::unknown()
        };

        match value_ty {
            Type::Never => {
                // This case can be entered when we use a type annotation like `Literal[1]`
                // in unreachable code, since we infer `Never` for `Literal`.  We call
                // `infer_expression` (instead of `infer_type_expression`) here to avoid
                // false-positive `invalid-type-form` diagnostics (`1` is not a valid type
                // expression).
                if !self.in_string_annotation() {
                    self.infer_expression(slice, TypeContext::default());
                }
                Type::unknown()
            }
            Type::SpecialForm(special_form) => {
                self.infer_parameterized_special_form_type_expression(subscript, special_form)
            }
            Type::KnownInstance(known_instance) => match known_instance {
                KnownInstanceType::SubscriptedProtocol(_) => {
                    report_invalid_type_form(InvalidTypeExpression::Protocol)
                }
                KnownInstanceType::SubscriptedGeneric(_) => {
                    report_invalid_type_form(InvalidTypeExpression::Generic)
                }
                KnownInstanceType::Deprecated(_) => {
                    report_invalid_type_form(InvalidTypeExpression::Deprecated)
                }
                KnownInstanceType::Field(_) => {
                    report_invalid_type_form(InvalidTypeExpression::Field)
                }
                KnownInstanceType::ConstraintSet(_) => {
                    report_invalid_type_form(InvalidTypeExpression::ConstraintSet)
                }
                KnownInstanceType::ConstraintSetSolution(_) => {
                    report_invalid_type_form(InvalidTypeExpression::ConstraintSetSolution)
                }
                KnownInstanceType::GenericContext(_) => {
                    report_invalid_type_form(InvalidTypeExpression::GenericContext)
                }
                KnownInstanceType::Specialization(_) => {
                    report_invalid_type_form(InvalidTypeExpression::Specialization)
                }
                KnownInstanceType::TypeAliasType(type_alias) => {
                    match type_alias.generic_context(self.db()) {
                        Some(generic_context) => self
                            .infer_explicit_type_alias_type_specialization(
                                subscript,
                                value_ty,
                                type_alias,
                                generic_context,
                                |alias| type_alias_application(db, env, alias),
                            ),
                        None => {
                            if !self.in_string_annotation() {
                                self.infer_expression(slice, TypeContext::default());
                            }
                            if let Some(builder) =
                                self.context.report_lint(&NOT_SUBSCRIPTABLE, subscript)
                            {
                                let mut diagnostic = builder.into_diagnostic(format_args!(
                                    "Cannot specialize non-generic type alias `{}`",
                                    type_alias.name(self.db())
                                ));
                                let secondary = self.context.secondary(&*subscript.value);
                                let value_type = type_alias.raw_value_type(self.db());
                                if value_type.is_specialized_generic(self.db()) {
                                    diagnostic.annotate(secondary.message(format_args!(
                                        "Alias to `{}`, which is already specialized",
                                        value_type.display(db, env)
                                    )));
                                } else {
                                    diagnostic.annotate(secondary.message(format_args!(
                                        "Alias to `{}`, which is not generic",
                                        value_type.display(db, env)
                                    )));
                                }
                            }

                            Type::unknown()
                        }
                    }
                }
                KnownInstanceType::Literal(ty) => {
                    if !self.in_string_annotation() {
                        self.infer_expression(slice, TypeContext::default());
                    }
                    if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, subscript) {
                        builder.into_diagnostic(format_args!(
                            "`{ty}` is not a generic class",
                            ty = ty.inner(self.db()).display(db, env)
                        ));
                    }
                    Type::unknown()
                }
                KnownInstanceType::WrappedOptional(_)
                | KnownInstanceType::WrappedOptionalClass(_) => {
                    if !self.in_string_annotation() {
                        self.infer_expression(slice, TypeContext::default());
                    }
                    if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, subscript) {
                        builder.into_diagnostic(format_args!(
                            "a wrapped optional cannot be specialized",
                        ));
                    }
                    Type::unknown()
                }
                KnownInstanceType::TypeVar(typevar) => {
                    // The type variable designated as a generic type alias by `typing.TypeAlias` can be explicitly specialized.
                    // ```py
                    // from typing import TypeVar, TypeAlias
                    // T = TypeVar('T')
                    // Annotated: TypeAlias = T
                    // _: Annotated[int] = 1  # valid
                    // ```
                    if typevar.identity(self.db()).kind(self.db()) == TypeVarKind::Pep613Alias {
                        self.infer_explicit_type_alias_specialization(subscript, value_ty, false)
                    } else {
                        if !self.in_string_annotation() {
                            self.infer_expression(slice, TypeContext::default());
                        }
                        if let Some(builder) =
                            self.context.report_lint(&INVALID_TYPE_FORM, subscript)
                        {
                            builder.into_diagnostic(format_args!(
                                "A type variable itself cannot be specialized",
                            ));
                        }
                        Type::unknown()
                    }
                }
                KnownInstanceType::LiteralStringAlias(_)
                | KnownInstanceType::UnionType(_)
                | KnownInstanceType::Callable(_)
                | KnownInstanceType::Annotated(_)
                | KnownInstanceType::TypeGenericAlias(_) => {
                    self.infer_explicit_type_alias_specialization(subscript, value_ty, true)
                }
                KnownInstanceType::NewType(newtype) => {
                    if !self.in_string_annotation() {
                        self.infer_expression(&subscript.slice, TypeContext::default());
                    }
                    if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, subscript) {
                        builder.into_diagnostic(format_args!(
                            "`{}` is a `NewType` and cannot be specialized",
                            newtype.name(self.db())
                        ));
                    }
                    Type::unknown()
                }
                KnownInstanceType::Sentinel(sentinel) => {
                    if !self.in_string_annotation() {
                        self.infer_expression(&subscript.slice, TypeContext::default());
                    }
                    if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, subscript) {
                        builder.into_diagnostic(format_args!(
                            "`{}` is a sentinel and cannot be specialized",
                            sentinel.name(self.db())
                        ));
                    }
                    Type::unknown()
                }
                KnownInstanceType::NamedTupleSpec(_) => {
                    if !self.in_string_annotation() {
                        self.infer_expression(&subscript.slice, TypeContext::default());
                    }
                    if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, subscript) {
                        builder.into_diagnostic(format_args!(
                            "`NamedTuple` specs cannot be specialized",
                        ));
                    }
                    Type::unknown()
                }
                KnownInstanceType::FunctoolsPartial(_)
                | KnownInstanceType::FunctoolsPartialCall(_) => {
                    self.infer_type_expression(&subscript.slice);
                    if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, subscript) {
                        builder.into_diagnostic(format_args!(
                            "`functools.partial` instances cannot be specialized",
                        ));
                    }
                    Type::unknown()
                }
                KnownInstanceType::MethodWrapper(wrapper) => {
                    if !self.in_string_annotation() {
                        self.infer_expression(&subscript.slice, TypeContext::default());
                    }
                    if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, subscript) {
                        builder.into_diagnostic(format_args!(
                            "`{}` instances cannot be specialized",
                            wrapper.class(db).name(env.python_version(db)),
                        ));
                    }
                    Type::unknown()
                }
                KnownInstanceType::Range(_) => {
                    if !self.in_string_annotation() {
                        self.infer_expression(&subscript.slice, TypeContext::default());
                    }
                    if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, subscript) {
                        builder.into_diagnostic(format_args!(
                            "`range` instances cannot be specialized"
                        ));
                    }
                    Type::unknown()
                }
            },
            Type::Dynamic(DynamicType::UnknownGeneric(_)) => {
                self.infer_explicit_type_alias_specialization(subscript, value_ty, true)
            }
            Type::Dynamic(_) | Type::Divergent(_) => {
                // Infer slice as a value expression to avoid false-positive
                // `invalid-type-form` diagnostics, when we have e.g.
                // `MyCallable[[int, str], None]` but `MyCallable` is dynamic.
                if !self.in_string_annotation() {
                    self.infer_expression(slice, TypeContext::default());
                }
                value_ty
            }
            Type::ClassLiteral(class) => {
                match (class.generic_context(self.db()), class.as_static()) {
                    (Some(generic_context), Some(static_class)) => self
                        .infer_explicit_class_specialization(
                            subscript,
                            value_ty,
                            static_class,
                            generic_context,
                            |class| specialized_class_instance(db, env, class),
                        ),
                    _ => {
                        if !self.in_string_annotation() {
                            self.infer_expression(slice, TypeContext::default());
                        }
                        self.report_invalid_type_expression(
                            subscript,
                            format_args!(
                                "Non-generic class `{}` cannot be specialized in a type expression",
                                class.name(db)
                            ),
                        );
                        Type::unknown()
                    }
                }
            }
            Type::GenericAlias(_) => {
                self.infer_explicit_type_alias_specialization(subscript, value_ty, true)
            }
            Type::LiteralValue(literal) if literal.is_string() => {
                self.infer_expression(slice, TypeContext::default());
                // For stringified TypeAlias; remove once properly supported
                todo_type!("string literal subscripted in type expression")
            }
            Type::Union(union) => self.infer_union_subscript_type_expression(
                subscript,
                union,
                union.elements(db).iter().copied(),
            ),
            _ => {
                if !self.in_string_annotation() {
                    self.infer_expression(slice, TypeContext::default());
                }
                if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, subscript) {
                    builder.into_diagnostic(format_args!(
                        "Invalid subscript of object of type `{}` in a {}",
                        value_ty.display(db, env),
                        self.type_expression_context()
                    ));
                }
                Type::unknown()
            }
        }
    }

    fn infer_union_subscript_type_expression(
        &mut self,
        subscript: &ast::ExprSubscript,
        union: UnionType<'db>,
        operands: impl Iterator<Item = Type<'db>>,
    ) -> Type<'db> {
        let db = self.db();
        let mut union_builder = UnionBuilder::new(db, self.program_environment())
            .or_recursively_defined(union.recursively_defined(db));

        for (index, operand) in operands.enumerate() {
            let mut speculative_builder = self.speculate();
            let subscript_ty =
                speculative_builder.infer_subscript_type_expression(subscript, operand);
            if index == 0 {
                self.extend(speculative_builder);
            } else {
                self.context.extend(&speculative_builder.context.finish());
            }
            union_builder = union_builder.add(subscript_ty);
        }

        union_builder.build()
    }

    fn infer_parameterized_legacy_typing_alias(
        &mut self,
        subscript_node: &ast::ExprSubscript,
        alias: LegacyStdlibAlias,
    ) -> Type<'db> {
        let db = self.db();
        let arguments = &*subscript_node.slice;
        let args = if let ast::Expr::Tuple(t) = arguments
            && !t.is_anon_named_tuple
        {
            &*t.elts
        } else {
            std::slice::from_ref(arguments)
        };

        let AliasSpec {
            class,
            expected_argument_number,
        } = alias.alias_spec();

        if args.len() != expected_argument_number {
            if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, subscript_node) {
                let noun = if expected_argument_number == 1 {
                    "argument"
                } else {
                    "arguments"
                };
                builder.into_diagnostic(format_args!(
                    "Legacy alias `{alias}` expected exactly {expected_argument_number} {noun}, \
                    got {}",
                    args.len()
                ));
            }
        }
        let ty = class.to_specialized_instance(
            db,
            self.program_environment(),
            args.iter()
                .map(|node| self.infer_type_expression(node))
                .collect::<Vec<_>>(),
        );
        if arguments.is_tuple_expr() {
            self.store_expression_type(arguments, ty);
        }
        ty
    }

    /// Infer the type of a `Callable[...]` type expression.
    pub(crate) fn infer_callable_type(&mut self, subscript: &ast::ExprSubscript) -> Type<'db> {
        fn inner<'db>(
            builder: &mut TypeInferenceBuilder<'db, '_>,
            subscript: &ast::ExprSubscript,
        ) -> Type<'db> {
            let db = builder.db();

            let arguments_slice = &*subscript.slice;

            let mut arguments = match arguments_slice {
                ast::Expr::Tuple(tuple) => Either::Left(tuple.iter()),
                _ => {
                    builder.infer_callable_parameter_types(arguments_slice);
                    Either::Right(std::iter::empty::<&ast::Expr>())
                }
            };

            let first_argument = arguments.next();

            let previously_allowed_concatenate = builder
                .context
                .inference_flags
                .replace(InferenceFlags::IN_VALID_CONCATENATE_CONTEXT, true);
            let parameters =
                first_argument.and_then(|arg| builder.infer_callable_parameter_types(arg));
            builder.context.inference_flags.set(
                InferenceFlags::IN_VALID_CONCATENATE_CONTEXT,
                previously_allowed_concatenate,
            );

            let return_type = arguments
                .next()
                .map(|arg| builder.infer_type_expression(arg));

            let callable_type = if parameters.is_none()
                && let Some(first_argument) = first_argument
                && let ast::Expr::List(list) = first_argument
                && let [single_param] = &list.elts[..]
                && single_param.is_ellipsis_literal_expr()
            {
                builder.store_expression_type(single_param, Type::unknown());
                if let Some(mut diagnostic) = builder.report_invalid_type_expression(
                    first_argument,
                    "`[...]` is not a valid parameter list for `Callable`",
                ) {
                    if let Some(returns) = return_type {
                        diagnostic.set_primary_annotation_message(format_args!(
                            "Did you mean `Callable[..., {}]`?",
                            returns.display(db, builder.program_environment())
                        ));
                        if !builder.in_string_annotation()
                            && !source_text(db, builder.file())
                                .contains_line_break(first_argument.range())
                        {
                            diagnostic.help("Replace `[...]` with `...`");
                            diagnostic.set_fix(Fix::unsafe_edit(Edit::range_replacement(
                                "...".to_string(),
                                first_argument.range(),
                            )));
                        }
                    }
                }
                Type::single_callable(
                    db,
                    Signature::new(
                        Parameters::unknown(),
                        return_type.unwrap_or_else(Type::unknown),
                    ),
                )
            } else {
                let correct_argument_number = if let Some(third_argument) = arguments.next() {
                    builder.infer_type_expression(third_argument);
                    for argument in arguments {
                        builder.infer_type_expression(argument);
                    }
                    false
                } else {
                    return_type.is_some()
                };

                if !correct_argument_number {
                    report_invalid_arguments_to_callable(&builder.context, subscript);
                }

                if correct_argument_number
                    && let (Some(parameters), Some(return_type)) = (parameters, return_type)
                {
                    Type::single_callable(db, Signature::new(parameters, return_type))
                } else {
                    Type::Callable(CallableType::unknown(db))
                }
            };

            // `Signature` / `Parameters` are not a `Type` variant, so we're storing
            // the outer callable type on these expressions instead.
            //
            // basedpython: except on the `dynamic` of `Callable[dynamic, R]`, which is a type
            for expression in std::iter::once(arguments_slice).chain(first_argument) {
                if builder.expressions.get(expression.into()).is_none() {
                    builder.store_expression_type(expression, callable_type);
                }
            }

            callable_type
        }

        // There is disagreement among type checkers about whether `Callable` annotations
        // in the global scope or similar should be considered to create an implicit generic context.
        // For now, we do not report unbound type variables in any `Callable` contexts, but we may
        // decide to revisit this in the future.
        let previous_check_unbound_typevars = self
            .context
            .inference_flags
            .replace(InferenceFlags::CHECK_UNBOUND_TYPEVARS, false);
        let result = inner(self, subscript);
        self.context.inference_flags.set(
            InferenceFlags::CHECK_UNBOUND_TYPEVARS,
            previous_check_unbound_typevars,
        );
        result
    }

    /// Return the single argument of a subscripted special form, e.g. `T` from `Not[T]`.
    /// Report a diagnostic if the subscript does not contain exactly one argument.
    fn expect_single_argument<'a>(
        &mut self,
        subscript: &'a ast::ExprSubscript,
        special_form: SpecialFormType,
    ) -> Option<&'a ast::Expr> {
        let ast::Expr::Tuple(tuple) = &*subscript.slice else {
            return Some(&subscript.slice);
        };
        if tuple.is_anon_named_tuple {
            return Some(&subscript.slice);
        }
        if let [argument] = tuple.elts.as_slice() {
            return Some(argument);
        }

        if !self.in_string_annotation() {
            for argument in &tuple.elts {
                self.infer_expression(argument, TypeContext::default());
            }
        }
        report_invalid_argument_number_to_special_form(
            &self.context,
            subscript,
            special_form,
            tuple.elts.len(),
            1,
        );
        None
    }

    fn infer_parameterized_special_form_type_expression(
        &mut self,
        subscript: &ast::ExprSubscript,
        special_form: SpecialFormType,
    ) -> Type<'db> {
        let env = self.program_environment();
        let db = self.db();
        let arguments_slice = &*subscript.slice;
        match special_form {
            SpecialFormType::Annotated => self
                .parse_subscription_of_annotated_special_form(
                    subscript,
                    Self::infer_type_expression,
                )
                .unwrap_or_else(Type::unknown),
            SpecialFormType::Literal => match self.infer_literal_parameter_type(arguments_slice) {
                Ok(ty) => ty,
                Err(nodes) => {
                    for node in nodes {
                        let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, node)
                        else {
                            continue;
                        };
                        builder.into_diagnostic(
                            "Type arguments for `Literal` must be `None`, \
                            a literal value (int, bool, str, or bytes), or an enum member",
                        );
                    }
                    Type::unknown()
                }
            },
            SpecialFormType::Optional => {
                let param_type = self.infer_type_expression(arguments_slice);
                // a subscript that holds a run is a tuple, however many items it has
                if let ast::Expr::Tuple(arguments) = arguments_slice
                    && !arguments.parenthesized
                    && arguments
                        .iter()
                        .any(|argument| self.report_run_of_operands(argument, special_form))
                {
                    return Type::unknown();
                }
                UnionType::from_two_elements_leave_aliases(db, env, param_type, Type::none(db, env))
            }
            SpecialFormType::Union => {
                // TODO: Support the union of a `TypeVarTuple`'s elements. Until then, reject
                // `Union[*Ts]` and recover to `object` rather than treating `Ts` as one member.
                let arguments = if let ast::Expr::Tuple(tuple) = arguments_slice {
                    &*tuple.elts
                } else {
                    std::slice::from_ref(arguments_slice)
                };
                let mut has_unpacked_typevartuple = false;
                let union_ty = UnionType::from_elements_leave_aliases(
                    db,
                    env,
                    arguments.iter().map(|argument| {
                        let ty = self.infer_type_expression(argument);
                        if self.report_run_of_operands(argument, special_form) {
                            return Type::unknown();
                        }
                        if self
                            .type_expression_flags(argument)
                            .contains(TypeExpressionFlags::UNPACK)
                        {
                            let is_typevartuple =
                                matches!(
                                    ty,
                                    Type::TypeVar(typevar) if typevar.is_typevartuple(db)
                                ) || if let ast::Expr::Subscript(subscript) = argument {
                                    matches!(
                                        self.expression_type(&subscript.slice),
                                        Type::TypeVar(typevar) if typevar.is_typevartuple(db)
                                    )
                                } else {
                                    false
                                };

                            if is_typevartuple {
                                has_unpacked_typevartuple = true;
                                if !ty.is_unknown()
                                    && let Some(builder) =
                                        self.context.report_lint(&INVALID_TYPE_FORM, argument)
                                {
                                    diagnostic::add_type_expression_reference_link(
                                        builder.into_diagnostic(
                                            "Unpacking a `TypeVarTuple` in `Union` \
                                            is not supported",
                                        ),
                                    );
                                }
                            }
                        }
                        ty
                    }),
                );
                let ty = if has_unpacked_typevartuple {
                    Type::object()
                } else {
                    union_ty
                };
                if arguments_slice.is_tuple_expr() {
                    self.store_expression_type(arguments_slice, ty);
                }
                ty
            }
            SpecialFormType::TypingCallable | SpecialFormType::CollectionsAbcCallable => {
                self.infer_callable_type(subscript)
            }

            // `ty_extensions` special forms
            SpecialFormType::Not => {
                let negated_type = self
                    .expect_single_argument(subscript, special_form)
                    .map_or_else(Type::unknown, |argument| {
                        self.infer_type_expression(argument).negate(db, env)
                    });
                if arguments_slice.is_tuple_expr() {
                    self.store_expression_type(arguments_slice, negated_type);
                }
                negated_type
            }
            SpecialFormType::Intersection => {
                let elements = match arguments_slice {
                    ast::Expr::Tuple(tuple) => Either::Left(tuple.iter()),
                    element => Either::Right(std::iter::once(element)),
                };

                let ty = elements
                    .fold(IntersectionBuilder::new(db, env), |builder, element| {
                        builder.add_positive(self.infer_type_expression(element))
                    })
                    .build();

                if matches!(arguments_slice, ast::Expr::Tuple(_)) {
                    self.store_expression_type(arguments_slice, ty);
                }
                ty
            }
            SpecialFormType::UnsafeUnion => {
                let elements = match arguments_slice {
                    ast::Expr::Tuple(tuple) => Either::Left(tuple.iter()),
                    element => Either::Right(std::iter::once(element)),
                };

                let ty = UnsafeUnionType::from_elements(
                    db,
                    env,
                    elements
                        .map(|element| self.infer_type_expression(element))
                        .collect::<Vec<_>>(),
                );

                if matches!(arguments_slice, ast::Expr::Tuple(_)) {
                    self.store_expression_type(arguments_slice, ty);
                }
                ty
            }
            SpecialFormType::LiteralRange => self.infer_range_type_expression(subscript),
            SpecialFormType::Overlapping => {
                let arguments = if let ast::Expr::Tuple(tuple) = arguments_slice
                    && !tuple.is_anon_named_tuple
                {
                    &*tuple.elts
                } else {
                    std::slice::from_ref(arguments_slice)
                };
                let num_arguments = arguments.len();
                let type_argument = if num_arguments == 1 {
                    self.infer_type_expression(&arguments[0])
                } else {
                    if !self.in_string_annotation() {
                        for argument in arguments {
                            self.infer_expression(argument, TypeContext::default());
                        }
                    }
                    report_invalid_argument_number_to_special_form(
                        &self.context,
                        subscript,
                        special_form,
                        num_arguments,
                        1,
                    );
                    Type::unknown()
                };
                let overlapping = OverlappingType::from_type_expression(db, type_argument);
                if arguments_slice.is_tuple_expr() {
                    self.store_expression_type(arguments_slice, overlapping);
                }
                overlapping
            }
            SpecialFormType::Top => {
                let arg = self
                    .expect_single_argument(subscript, special_form)
                    .map_or_else(Type::unknown, |argument| {
                        self.infer_type_expression(argument)
                    });
                arg.top_materialization(db, env)
            }
            SpecialFormType::Bottom => {
                let arg = self
                    .expect_single_argument(subscript, special_form)
                    .map_or_else(Type::unknown, |argument| {
                        self.infer_type_expression(argument)
                    });
                arg.bottom_materialization(db, env)
            }
            SpecialFormType::TypeOf => {
                // basedpython: a type expression describes a place, which reaches its value
                // again after something may have advanced a generator in it
                let type_of_type = self
                    .expect_single_argument(subscript, special_form)
                    .map_or_else(Type::unknown, |argument| {
                        self.infer_expression(argument, TypeContext::default())
                    })
                    .forget_generator_items(db, env);
                if arguments_slice.is_tuple_expr() {
                    self.store_expression_type(arguments_slice, type_of_type);
                }
                type_of_type
            }
            SpecialFormType::TypeForm => {
                let type_argument = self
                    .expect_single_argument(subscript, special_form)
                    .map_or_else(Type::unknown, |argument| {
                        self.infer_type_expression(argument)
                    });
                if arguments_slice.is_tuple_expr() {
                    self.store_expression_type(arguments_slice, type_argument);
                }
                TypeFormType::from_type_expression(db, type_argument)
            }

            SpecialFormType::CallableTypeOf | SpecialFormType::RegularCallableTypeOf => {
                let Some(argument) = self.expect_single_argument(subscript, special_form) else {
                    if arguments_slice.is_tuple_expr() {
                        self.store_expression_type(arguments_slice, Type::unknown());
                    }
                    return Type::unknown();
                };

                let argument_type = self.infer_expression(argument, TypeContext::default());
                let Some(callable_type) = argument_type
                    .try_upcast_to_callable_with_recursive_fallback(
                        db,
                        env,
                        self.recursive_type_expression_definition(),
                    )
                    .map(|callables| {
                        if special_form == SpecialFormType::RegularCallableTypeOf {
                            callables
                                .map(|callable| callable.into_regular(db))
                                .to_type(db, env)
                        } else {
                            callables.to_type(db, env)
                        }
                    })
                else {
                    if let Some(builder) = self
                        .context
                        .report_lint(&INVALID_TYPE_FORM, arguments_slice)
                    {
                        builder.into_diagnostic(format_args!(
                            "Expected the first argument to `{special_form}` \
                                 to be a callable object, \
                                 but got an object of type `{actual_type}`",
                            actual_type = argument_type.display(db, env)
                        ));
                    }
                    if arguments_slice.is_tuple_expr() {
                        self.store_expression_type(arguments_slice, Type::unknown());
                    }
                    return Type::unknown();
                };

                if arguments_slice.is_tuple_expr() {
                    self.store_expression_type(arguments_slice, callable_type);
                }
                callable_type
            }
            SpecialFormType::LegacyStdlibAlias(alias) => {
                self.infer_parameterized_legacy_typing_alias(subscript, alias)
            }
            SpecialFormType::TypeQualifier(qualifier) => {
                if self.inference_flags().intersects(
                    InferenceFlags::IN_PARAMETER_ANNOTATION
                        | InferenceFlags::IN_RETURN_TYPE
                        | InferenceFlags::IN_TYPE_ALIAS,
                ) {
                    self.report_invalid_type_expression(
                        subscript,
                        format_args!(
                            "Type qualifier `{qualifier}` is not allowed in {}s",
                            self.inference_flags().type_expression_context(),
                        ),
                    );
                } else {
                    self.report_invalid_type_expression(
                        subscript,
                        format_args!(
                            "Type qualifier `{qualifier}` is not allowed in type expressions \
                            (only in annotation expressions)",
                        ),
                    );
                }
                self.infer_type_expression(arguments_slice)
            }
            SpecialFormType::TypeIs => match arguments_slice {
                ast::Expr::Tuple(_) => {
                    if !self.in_string_annotation() {
                        self.infer_expression(arguments_slice, TypeContext::default());
                    }

                    if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, subscript) {
                        let diag = builder.into_diagnostic(
                            "Special form `typing.TypeIs` expected exactly one type parameter",
                        );
                        diagnostic::add_type_expression_reference_link(diag);
                    }

                    Type::unknown()
                }
                _ => {
                    let narrowed = self.infer_type_expression(arguments_slice);
                    let expanded = narrowed.expand_eagerly(db, env);

                    if expanded.is_divergent() {
                        expanded
                    } else {
                        TypeIsType::from_type_expression(self.db(), narrowed)
                    }
                }
            },
            SpecialFormType::TypeGuard => match arguments_slice {
                ast::Expr::Tuple(_) => {
                    if !self.in_string_annotation() {
                        self.infer_expression(arguments_slice, TypeContext::default());
                    }

                    if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, subscript) {
                        let diag = builder.into_diagnostic(
                            "Special form `typing.TypeGuard` expected exactly one type parameter",
                        );
                        diagnostic::add_type_expression_reference_link(diag);
                    }

                    Type::unknown()
                }
                _ => TypeGuardType::unbound(self.db(), self.infer_type_expression(arguments_slice)),
            },
            SpecialFormType::Concatenate => {
                if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, subscript) {
                    let mut diag = builder.into_diagnostic(format_args!(
                        "`typing.Concatenate` is not allowed in this context in a {}",
                        self.type_expression_context()
                    ));
                    diag.info("`typing.Concatenate` is only valid:");
                    diag.info(" - as the first argument to `Callable`");
                    diag.info(" - as a type argument for a `ParamSpec` parameter");
                }

                let arguments = if let ast::Expr::Tuple(tuple) = arguments_slice
                    && !tuple.is_anon_named_tuple
                {
                    &*tuple.elts
                } else {
                    std::slice::from_ref(arguments_slice)
                };

                for (i, argument) in arguments.iter().enumerate() {
                    if argument.is_ellipsis_literal_expr() {
                        // The trailing `...` in `Concatenate[int, str, ...]` is valid;
                        // store without going through type-expression inference.
                        self.store_expression_type(argument, Type::unknown());
                    } else if i < arguments.len() - 1 {
                        let previously_allowed_paramspec = self
                            .context
                            .inference_flags
                            .replace(InferenceFlags::ALLOW_PARAMSPEC_TYPE_EXPR, false);
                        self.infer_type_expression(argument);
                        self.context.inference_flags.set(
                            InferenceFlags::ALLOW_PARAMSPEC_TYPE_EXPR,
                            previously_allowed_paramspec,
                        );
                    } else {
                        let previously_allowed_paramspec = self
                            .context
                            .inference_flags
                            .replace(InferenceFlags::ALLOW_PARAMSPEC_TYPE_EXPR, true);
                        self.infer_type_expression(argument);
                        self.context.inference_flags.set(
                            InferenceFlags::ALLOW_PARAMSPEC_TYPE_EXPR,
                            previously_allowed_paramspec,
                        );
                    }
                }

                if arguments_slice.is_tuple_expr() {
                    self.store_expression_type(arguments_slice, Type::unknown());
                }

                Type::Dynamic(DynamicType::InvalidConcatenateUnknown)
            }
            SpecialFormType::Unpack => {
                self.store_type_expression_flags(
                    ast::ExprRef::from(subscript),
                    TypeExpressionFlags::UNPACK,
                );

                let inference_flags = self.inference_flags();
                let is_nested_unpack =
                    inference_flags.contains(InferenceFlags::IN_UNPACK_TYPE_ARGUMENT);
                let is_nested_kwargs = inference_flags
                    .contains(InferenceFlags::IN_KWARG_ANNOTATION)
                    && inference_flags.contains(InferenceFlags::IN_NESTED_TYPE_EXPRESSION);
                let is_invalid_context = !inference_flags.intersects(
                    InferenceFlags::IN_VARARG_ANNOTATION
                        | InferenceFlags::IN_KWARG_ANNOTATION
                        | InferenceFlags::IN_VALID_UNPACK_CONTEXT,
                );

                let previously_in_unpack_type_argument = self
                    .context
                    .inference_flags
                    .replace(InferenceFlags::IN_UNPACK_TYPE_ARGUMENT, true);
                let inner_ty = if self.in_string_annotation()
                    && (is_nested_unpack || is_nested_kwargs || is_invalid_context)
                {
                    // Invalid string annotations never execute, so their operands must not
                    // produce runtime errors even though their inferred types are still needed.
                    let mut speculative = self.speculate_without_diagnostics();
                    let inner_ty = speculative.infer_type_expression(arguments_slice);
                    self.extend(speculative);
                    inner_ty
                } else {
                    self.infer_type_expression(arguments_slice)
                };
                self.context.inference_flags.set(
                    InferenceFlags::IN_UNPACK_TYPE_ARGUMENT,
                    previously_in_unpack_type_argument,
                );

                if is_nested_unpack {
                    if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, subscript) {
                        diagnostic::add_type_expression_reference_link(
                            builder.into_diagnostic("`Unpack` cannot be nested"),
                        );
                    }
                    return Type::unknown();
                }

                if is_nested_kwargs {
                    if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, subscript) {
                        diagnostic::add_type_expression_reference_link(builder.into_diagnostic(
                            "`Unpack` is only valid as the top-level `**kwargs` annotation form",
                        ));
                    }
                    return Type::unknown();
                }

                if is_invalid_context {
                    if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, subscript) {
                        diagnostic::add_type_expression_reference_link(builder.into_diagnostic(
                            format_args!(
                                "`Unpack` is not allowed in {}s",
                                self.type_expression_context()
                            ),
                        ));
                    }
                    return Type::unknown();
                }

                if self
                    .inference_flags()
                    .contains(InferenceFlags::IN_KWARG_ANNOTATION)
                {
                    return inner_ty;
                }

                let inner_ty = inner_ty.resolve_type_alias(db);

                // Preserve valid unpack targets so that `Unpack[...]` follows the same
                // argument-binding path as an equivalent starred annotation.
                if let Some(target) = unpack_target(self.db(), inner_ty) {
                    target
                } else if inner_ty == Type::any() && self.gradual_reading().is_explicit() {
                    // `Unpack[Any]` is the `*dynamic` of a python version without `*Any`
                    Type::homogeneous_tuple(db, env, inner_ty)
                } else {
                    self.store_type_expression_flags(
                        ast::ExprRef::from(subscript),
                        TypeExpressionFlags::INVALID_UNPACK,
                    );
                    if !inner_ty.is_unknown()
                        && let Some(builder) =
                            self.context.report_lint(&INVALID_TYPE_FORM, subscript)
                    {
                        diagnostic::add_type_expression_reference_link(builder.into_diagnostic(
                            "`Unpack` can only unpack a tuple type or `TypeVarTuple`",
                        ));
                    }
                    Type::homogeneous_tuple(db, env, Type::unknown())
                }
            }
            SpecialFormType::Repeating => {
                self.store_type_expression_flags(
                    ast::ExprRef::from(subscript),
                    TypeExpressionFlags::UNPACK,
                );
                let is_valid_context = self
                    .inference_flags()
                    .contains(InferenceFlags::IN_VALID_UNPACK_CONTEXT);
                let element = self.infer_type_expression(arguments_slice);
                if is_valid_context {
                    return Type::tuple(TupleType::new(
                        db,
                        env.program(db),
                        TupleSpec::run(db, env, element),
                    ));
                }
                if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, subscript) {
                    diagnostic::add_type_expression_reference_link(builder.into_diagnostic(
                        "`Repeating` is only valid as an element of a `tuple` or as a type \
                         argument of a type parameter pack",
                    ));
                }
                Type::unknown()
            }
            SpecialFormType::NoReturn
            | SpecialFormType::Never
            | SpecialFormType::AlwaysTruthy
            | SpecialFormType::AlwaysFalsy => {
                if !self.in_string_annotation() {
                    self.infer_expression(arguments_slice, TypeContext::default());
                }

                if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, subscript) {
                    builder.into_diagnostic(format_args!(
                        "Type `{special_form}` expected no type parameter",
                    ));
                }
                Type::unknown()
            }
            SpecialFormType::TypingSelf
            | SpecialFormType::TypeAlias
            | SpecialFormType::TypedDict(_)
            | SpecialFormType::Unknown
            | SpecialFormType::Divergent
            | SpecialFormType::Todo
            | SpecialFormType::Any
            | SpecialFormType::NamedTuple => {
                if !self.in_string_annotation() {
                    self.infer_expression(arguments_slice, TypeContext::default());
                }

                if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, subscript) {
                    builder.into_diagnostic(format_args!(
                        "Special form `{special_form}` expected no type parameter",
                    ));
                }
                Type::unknown()
            }
            SpecialFormType::LiteralString => {
                self.infer_expression(arguments_slice, TypeContext::default());
                if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, subscript) {
                    let mut diag =
                        builder.into_diagnostic("`LiteralString` expects no type parameter");

                    if self
                        .speculate_without_diagnostics()
                        .infer_literal_parameter_type(arguments_slice)
                        .is_ok()
                    {
                        diag.annotate(
                            self.context
                                .secondary(&*subscript.value)
                                .message("Did you mean `Literal`?"),
                        );
                        diag.set_concise_message(
                            "`LiteralString` expects no type parameter - did you mean `Literal`?",
                        );
                        if let Some(action) = diagnostic::import_literal_for_fix(
                            &self.context,
                            subscript.value.start(),
                        ) {
                            diag.help("Replace `LiteralString` with `Literal`");
                            diag.set_fix_adding_imports(
                                Fix::unsafe_edits(
                                    Edit::range_replacement(
                                        action.symbol_text().to_string(),
                                        subscript.value.range(),
                                    ),
                                    action.import().cloned(),
                                ),
                                action.fix_import(),
                            );
                        }
                    }
                }
                Type::unknown()
            }
            SpecialFormType::Type => self.infer_subclass_of_type_expression(arguments_slice),
            SpecialFormType::Tuple => Type::tuple(self.infer_tuple_type_expression(subscript)),
            SpecialFormType::Generic | SpecialFormType::Protocol => {
                if !self.in_string_annotation() {
                    self.infer_expression(arguments_slice, TypeContext::default());
                }
                if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, subscript) {
                    builder.into_diagnostic(format_args!(
                        "`{special_form}` is not allowed in {}s",
                        self.type_expression_context(),
                    ));
                }
                Type::unknown()
            }
        }
    }

    /// basedpython: `basedpython_extensions.LiteralRange[start, stop]`, the exact ints `v` with
    /// `start <= v < stop`. its arguments are values, as `Literal`'s are: an int literal, a
    /// negated one, or `None` for an open end
    pub(crate) fn infer_range_type_expression(
        &mut self,
        subscript: &ast::ExprSubscript,
    ) -> Type<'db> {
        let arguments_slice = &*subscript.slice;
        let arguments = if let ast::Expr::Tuple(tuple) = arguments_slice
            && !tuple.is_anon_named_tuple
        {
            &*tuple.elts
        } else {
            std::slice::from_ref(arguments_slice)
        };
        // a wrong number of arguments is reported for the form as a whole, so the arguments
        // themselves are not checked: `LiteralRange[*(0, 3)]` gets one diagnostic, not two
        let check_arguments = arguments.len() == 2;
        let ends: Vec<Option<RangeEnd>> = self.infer_as_evaluated(|builder| {
            arguments
                .iter()
                .map(|argument| builder.infer_range_end(argument, check_arguments))
                .collect()
        });

        let ty = match ends.as_slice() {
            [Some(start), Some(stop)] => self
                .range_from_ends(subscript, arguments, *start, *stop)
                .unwrap_or_else(Type::unknown),
            [_, _] => Type::unknown(),
            _ => {
                report_invalid_argument_number_to_special_form(
                    &self.context,
                    subscript,
                    SpecialFormType::LiteralRange,
                    arguments.len(),
                    2,
                );
                Type::unknown()
            }
        };
        if arguments_slice.is_tuple_expr() {
            self.store_expression_type(arguments_slice, ty);
        }
        ty
    }

    /// read one argument of `LiteralRange`, reporting it, when `report` is set, if it is not an
    /// int literal or `None`
    fn infer_range_end(&mut self, argument: &ast::Expr, report: bool) -> Option<RangeEnd> {
        // `None` for a number that is not an int, `Some(None)` for an int past `u64`
        let magnitude = |number: &ast::ExprNumberLiteral| match &number.value {
            ast::Number::Int(int) => Some(int.as_u64().map(i128::from)),
            _ => None,
        };
        let end = match argument {
            ast::Expr::NoneLiteral(_) => Some(RangeEnd::Open),
            ast::Expr::NumberLiteral(number) => {
                magnitude(number).map(|value| value.map_or(RangeEnd::OutOfRange, RangeEnd::Closed))
            }
            ast::Expr::UnaryOp(ast::ExprUnaryOp {
                op: ast::UnaryOp::USub,
                operand,
                ..
            }) => match &**operand {
                ast::Expr::NumberLiteral(number) => magnitude(number).map(|value| {
                    value.map_or(RangeEnd::OutOfRange, |value| RangeEnd::Closed(-value))
                }),
                _ => None,
            },
            _ => None,
        };
        if end.is_some() || !self.in_string_annotation() {
            self.infer_expression(argument, TypeContext::default());
        }
        if end.is_none()
            && report
            && let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, argument)
        {
            builder.into_diagnostic(
                "Type arguments for `LiteralRange` must be int literals or `None`",
            );
        }
        end
    }

    /// the type `LiteralRange[start, stop]` denotes, or `None` when the ends do not name a range
    /// `LiteralRange` can spell, which is reported
    fn range_from_ends(
        &mut self,
        subscript: &ast::ExprSubscript,
        arguments: &[ast::Expr],
        start: RangeEnd,
        stop: RangeEnd,
    ) -> Option<Type<'db>> {
        // the limits are spelled as the int literals an argument can be, since a power such as
        // `-2**63` is no argument `LiteralRange` accepts
        let report = |builder: &Self, node: &ast::Expr, message: String| {
            if let Some(diagnostic) = builder.context.report_lint(&INVALID_TYPE_FORM, node) {
                diagnostic.into_diagnostic(message);
            }
        };
        let (min, max) = (i64::MIN, i64::MAX);
        let past_max = i128::from(max) + 1;
        let [start_node, stop_node] = arguments else {
            return None;
        };
        // `start` is the smallest value, so it must fit in `i64`. `stop` is one past the largest,
        // so it may be one past `i64::MAX`
        let lower = match start {
            RangeEnd::Open => None,
            RangeEnd::Closed(value) if let Ok(value) = i64::try_from(value) => Some(value),
            RangeEnd::Closed(_) | RangeEnd::OutOfRange => {
                report(
                    self,
                    start_node,
                    format!("The start of a `LiteralRange` must be between `{min}` and `{max}`"),
                );
                return None;
            }
        };
        let stop = match stop {
            RangeEnd::Open => None,
            RangeEnd::Closed(value) if (i128::from(min)..=past_max).contains(&value) => Some(value),
            RangeEnd::Closed(_) | RangeEnd::OutOfRange => {
                report(
                    self,
                    stop_node,
                    format!(
                        "The stop of a `LiteralRange` must be between `{min}` and `{past_max}`"
                    ),
                );
                return None;
            }
        };
        if let (Some(lower), Some(stop)) = (lower, stop)
            && i128::from(lower) >= stop
        {
            if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, subscript) {
                builder
                    .into_diagnostic("A `LiteralRange` must hold at least one value; use `Never`");
            }
            return None;
        }
        // the largest value is one below `stop`, and below `i64::MIN` no value has a spelling
        let upper = match stop {
            None => None,
            Some(stop) => {
                let Ok(upper) = i64::try_from(stop - 1) else {
                    report(
                        self,
                        stop_node,
                        format!("A `LiteralRange` open below must stop above `{min}`"),
                    );
                    return None;
                };
                Some(upper)
            }
        };
        let interval = IntInterval::new(lower, upper)?;
        Some(interval.to_type(self.db(), false))
    }

    pub(crate) fn infer_literal_parameter_type<'param>(
        &mut self,
        parameters: &'param ast::Expr,
    ) -> Result<Type<'db>, Vec<&'param ast::Expr>> {
        // a literal's parameters are values python evaluates where they are written, an enum
        // member's class included
        self.infer_as_evaluated(|builder| builder.infer_literal_parameter_type_impl(parameters))
    }

    fn infer_literal_parameter_type_impl<'param>(
        &mut self,
        parameters: &'param ast::Expr,
    ) -> Result<Type<'db>, Vec<&'param ast::Expr>> {
        let db = self.db();
        let env = self.program_environment();
        let ty = match parameters {
            ast::Expr::Subscript(ast::ExprSubscript { value, slice, .. }) => {
                let value_ty = self.infer_expression(value, TypeContext::default());
                if matches!(value_ty, Type::SpecialForm(SpecialFormType::Literal)) {
                    let ty = self.infer_literal_parameter_type_impl(slice)?;

                    // This branch deals with annotations such as `Literal[Literal[1]]`.
                    // Here, we store the type for the inner `Literal[1]` expression:
                    self.store_expression_type(parameters, ty);
                    ty
                } else {
                    self.infer_expression(slice, TypeContext::default());
                    self.store_expression_type(parameters, Type::unknown());

                    return Err(vec![parameters]);
                }
            }
            ast::Expr::Tuple(tuple) if !tuple.parenthesized => {
                let mut errors = vec![];
                let mut builder = UnionBuilder::new(db, env);
                for elt in tuple {
                    match self.infer_literal_parameter_type_impl(elt) {
                        Ok(ty) => {
                            builder = builder.add(ty);
                        }
                        Err(nodes) => {
                            errors.extend(nodes);
                        }
                    }
                }
                if errors.is_empty() {
                    let union_type = builder.build();

                    // This branch deals with annotations such as `Literal[1, 2]`. Here, we
                    // store the type for the inner `1, 2` tuple-expression:
                    self.store_expression_type(parameters, union_type);

                    union_type
                } else {
                    self.store_expression_type(parameters, Type::unknown());

                    return Err(errors);
                }
            }

            literal @ (ast::Expr::StringLiteral(_)
            | ast::Expr::BytesLiteral(_)
            | ast::Expr::BooleanLiteral(_)
            | ast::Expr::NoneLiteral(_)) => self.infer_expression(literal, TypeContext::default()),
            literal @ ast::Expr::NumberLiteral(number) if number.value.is_int() => {
                self.infer_expression(literal, TypeContext::default())
            }

            // for negative and positive numbers
            ast::Expr::UnaryOp(unary @ ast::ExprUnaryOp { op, operand, .. })
                if matches!(op, ast::UnaryOp::USub | ast::UnaryOp::UAdd)
                    && matches!(
                        &**operand,
                        ast::Expr::NumberLiteral(ast::ExprNumberLiteral {
                            value: ast::Number::Int(_),
                            ..
                        })
                    ) =>
            {
                let ty = self.infer_unary_expression(unary);
                self.store_expression_type(parameters, ty);
                ty
            }
            // enum members and aliases to literal types
            ast::Expr::Name(_) | ast::Expr::Attribute(_) => {
                let subscript_ty = self.infer_expression(parameters, TypeContext::default());
                match subscript_ty {
                    // type aliases to literal types
                    Type::KnownInstance(KnownInstanceType::TypeAliasType(type_alias)) => {
                        let value_ty = type_alias.value_type(db);
                        if value_ty.is_literal_or_union_of_literals(db, env) {
                            return Ok(value_ty);
                        }
                    }
                    Type::KnownInstance(KnownInstanceType::Literal(ty)) => {
                        return Ok(ty.inner(self.db()));
                    }
                    // `Literal[SomeEnum.Member]`
                    Type::LiteralValue(literal) if literal.is_enum() => {
                        // Avoid promoting values originating from an explicitly annotated literal type.
                        return Ok(Type::LiteralValue(literal.to_unpromotable()));
                    }
                    // `Literal[SingletonEnum.Member]`, where `SingletonEnum.Member` simplifies to
                    // just `SingletonEnum`.
                    Type::NominalInstance(_) if subscript_ty.is_enum(db, env) => {
                        return Ok(subscript_ty);
                    }
                    // suppress false positives for e.g. members of functional-syntax enums
                    Type::Dynamic(DynamicType::Todo(_)) => {
                        return Ok(subscript_ty);
                    }
                    _ => {}
                }
                return Err(vec![parameters]);
            }
            _ => {
                if !self.in_string_annotation() {
                    self.infer_expression(parameters, TypeContext::default());
                }
                return Err(vec![parameters]);
            }
        };

        Ok(if let Type::LiteralValue(literal) = ty {
            // Avoid promoting values originating from an explicitly annotated literal type.
            Type::LiteralValue(literal.to_unpromotable())
        } else {
            ty
        })
    }

    /// basedpython: how this module reads the forms the typing spec gives a gradual meaning to
    pub(super) fn gradual_reading(&self) -> GradualReading {
        GradualReading::of(self.db(), self.file())
    }

    /// basedpython: whether `name` is the `_` that leaves a type argument out
    pub(super) fn is_type_hole(&self, name: &ast::ExprName) -> bool {
        name.id.as_str() == "_" && self.gradual_reading().is_explicit()
    }

    fn infer_type_hole(&mut self, name: &ast::ExprName) -> Type<'db> {
        let db = self.db();
        let env = self.program_environment();
        let is_filled = match self.type_holes {
            TypeHoles::Rejected | TypeHoles::Called(_) => false,
            TypeHoles::Binding => self
                .inference_flags()
                .contains(InferenceFlags::IN_NESTED_TYPE_EXPRESSION),
            TypeHoles::Given => true,
        };
        if is_filled {
            return Type::TypeVar(BoundTypeVarInstance::hole(
                db,
                env,
                self.file(),
                name.node_index.load(),
            ));
        }
        if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, name) {
            if self.type_holes == TypeHoles::Binding {
                let mut diagnostic =
                    builder.into_diagnostic("`_` leaves out a type argument, not a whole type");
                diagnostic.help("a declaration with no annotation takes the type of its value");
            } else {
                let mut diagnostic =
                    builder.into_diagnostic("Nothing here gives the type argument `_` leaves out");
                diagnostic.info(
                    "the value a declaration binds gives it, as in `x: list[_] = [1]`, and so \
                     does a call, as in `f[_, str](1, \"a\")`",
                );
                if self
                    .inference_flags()
                    .contains(InferenceFlags::IN_PARAMETER_ANNOTATION)
                    && self.is_basedpython_file()
                {
                    diagnostic
                        .help("a parameter that takes any argument says `*`, as in `list[*]`");
                }
            }
        }
        Type::unknown()
    }

    /// basedpython: report the `...` of `tuple[element, ...]` in a module that reads `...` as
    /// nothing but a whole parameter list
    fn report_lone_ellipsis(&self, element: &ast::Expr, ellipsis: &ast::Expr) {
        if !self.gradual_reading().is_explicit() {
            return;
        }
        let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, ellipsis) else {
            return;
        };
        let mut diagnostic =
            builder.into_diagnostic("`...` is a whole parameter list, not an element of a tuple");
        let source = source_text(self.db(), self.file());
        let element = &source[element.range()];
        if self.is_basedpython_file() {
            diagnostic.help(format_args!(
                "any number of `{element}` is `(*: {element})`"
            ));
        } else {
            diagnostic.help(format_args!(
                "any number of `{element}` is `tuple[Repeating[{element}]]`, with `Repeating` from \
                 `basedpython_extensions`"
            ));
        }
    }

    /// basedpython: reports `operand` where it is a run, the `*=int` of `Union[*=int]`, which
    /// stands for any number of types rather than for one, and returns whether it is
    fn report_run_of_operands(&self, operand: &ast::Expr, form: SpecialFormType) -> bool {
        if !matches!(ParameterField::of(operand), ParameterField::Variadic { .. }) {
            return false;
        }
        if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, operand) {
            builder.into_diagnostic(format_args!(
                "`{form}` does not take any number of type arguments"
            ));
        }
        true
    }

    /// basedpython: reports `ellipsis`, written where a whole parameter list goes, unless it is
    /// the parameter list `(...)`. a `...` on its own is how python writes unchecked parameters,
    /// which is `dynamic` here
    pub(super) fn check_whole_parameter_list(&self, ellipsis: &ast::ExprEllipsisLiteral) {
        if !self.is_basedpython_file()
            || !self.gradual_reading().is_explicit()
            || self.in_string_annotation()
        {
            return;
        }
        let tokens = self.module().tokens(self.db());
        let is_next = |token: Option<&Token>, kind| token.is_some_and(|token| token.kind() == kind);
        let before = tokens.before(ellipsis.start());
        let after = tokens.after(ellipsis.end());
        if is_next(
            before.iter().rfind(|token| !token.kind().is_trivia()),
            TokenKind::Lpar,
        ) && is_next(
            after.iter().find(|token| !token.kind().is_trivia()),
            TokenKind::Rpar,
        ) {
            return;
        }
        if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, ellipsis) {
            let mut diagnostic =
                builder.into_diagnostic("`...` on its own is not a parameter list");
            diagnostic.help(
                "write `(...)` for parameters nothing is known about, or `dynamic` to leave them \
                 unchecked",
            );
        }
    }

    /// basedpython: the parameters that `...` stands for where a whole parameter list goes, as in
    /// `(...) -> R`, `Callable[..., R]` and an argument for a `ParamSpec`
    pub(super) fn ellipsis_parameters(&self) -> Parameters<'db> {
        if self.gradual_reading().is_explicit() {
            Parameters::top()
        } else {
            Parameters::gradual_form()
        }
    }

    /// basedpython: the parameter list that `elements` write, where `params` are the parameters
    /// they were inferred as
    pub(super) fn written_parameters(
        &self,
        elements: &[ast::Expr],
        params: Vec<Parameter<'db>>,
    ) -> Parameters<'db> {
        // `*: *, **: *` leaves the rest of the list open, and no call satisfies every list it
        // stands for
        if let Some(fixed) = elements.len().checked_sub(2)
            && is_top_parameters(&elements[fixed..])
        {
            return Parameters::top_after(params.into_iter().take(fixed));
        }
        Parameters::from_written(
            self.db(),
            self.program_environment(),
            self.gradual_reading(),
            params,
        )
    }

    /// Infer the first argument to a `typing.Callable` type expression and returns the
    /// corresponding [`Parameters`].
    ///
    /// It returns `None` if the argument is invalid i.e., not a list of types, parameter
    /// specification, `typing.Concatenate`, or `...`.
    fn infer_callable_parameter_types(
        &mut self,
        parameters: &ast::Expr,
    ) -> Option<Parameters<'db>> {
        let env = self.program_environment();
        let db = self.db();
        match parameters {
            ast::Expr::EllipsisLiteral(ellipsis) => {
                self.check_whole_parameter_list(ellipsis);
                return Some(self.ellipsis_parameters());
            }
            // basedpython: `Callable[(int, str), R]` — tuples and parameter
            // lists are interchangeable. lower the parenthesized tuple to
            // a parameter list with the same shape semantics. positional
            // fields, named fields, variadic (`*name: T`), and kwargs
            // catch-all (`**name: T`) all map onto Parameter slots
            ast::Expr::Tuple(tuple) if tuple.parenthesized => {
                let params = self.infer_parameter_spec_elements(
                    &tuple.elts,
                    tuple.parameter_slash().map(|index| index as usize),
                    tuple.parameter_star().map(|index| index as usize),
                    |index| tuple.parameter_modifiers(index),
                );
                return Some(self.written_parameters(&tuple.elts, params));
            }
            ast::Expr::List(ast::ExprList { elts: params, .. }) => {
                if let [ast::Expr::EllipsisLiteral(_)] = &params[..] {
                    // Return `None` here so that we emit a specific diagnostic at the callsite.
                    return None;
                }

                let mut parameters = Vec::with_capacity(params.len());

                let previously_in_valid_unpack_context = self
                    .context
                    .inference_flags
                    .replace(InferenceFlags::IN_VALID_UNPACK_CONTEXT, true);
                for param in params {
                    let param_type = self.infer_type_expression(param);
                    let is_unpack = self
                        .type_expression_flags(param)
                        .contains(TypeExpressionFlags::UNPACK);

                    if is_unpack {
                        if let Type::TypeVar(typevar) = param_type
                            && typevar.is_typevartuple(self.db())
                        {
                            parameters.push(
                                Parameter::variadic(Name::new_static("args"))
                                    .with_annotated_type(Type::TypeVar(typevar))
                                    .with_starred_annotation(),
                            );
                            continue;
                        }

                        if param_type.exact_tuple_instance_spec(self.db()).is_some() {
                            parameters.push(
                                Parameter::variadic(Name::new_static("args"))
                                    .with_annotated_type(param_type)
                                    .with_starred_annotation(),
                            );
                            continue;
                        }
                    }

                    parameters
                        .push(Parameter::positional_only(None).with_annotated_type(param_type));
                }
                self.context.inference_flags.set(
                    InferenceFlags::IN_VALID_UNPACK_CONTEXT,
                    previously_in_valid_unpack_context,
                );

                return Some(Parameters::from_annotation(db, env, parameters));
            }
            ast::Expr::Subscript(subscript) => {
                let value_ty = self.infer_expression(&subscript.value, TypeContext::default());

                if matches!(value_ty, Type::SpecialForm(SpecialFormType::Concatenate)) {
                    return Some(self.infer_concatenate_special_form(subscript));
                }

                self.infer_subscript_type_expression(subscript, value_ty);

                // Non-Concatenate subscript (e.g. Unpack): fall back to todo
                return Some(Parameters::todo());
            }
            ast::Expr::Name(_) | ast::Expr::Attribute(_) => {
                if parameters
                    .as_name_expr()
                    .is_some_and(ast::ExprName::is_invalid)
                {
                    // This is a special case to avoid raising the error suggesting what the first
                    // argument should be. This only happens when there's already a syntax error like
                    // `Callable[]`.
                    return None;
                }
                let previously_allowed_paramspec = self
                    .context
                    .inference_flags
                    .replace(InferenceFlags::ALLOW_PARAMSPEC_TYPE_EXPR, true);
                // basedpython: `dynamic` is a name only a type expression has
                let previously_in_type_expression = self
                    .context
                    .inference_flags
                    .replace(InferenceFlags::IN_TYPE_EXPRESSION, true);
                let parameters_type = self.infer_type_expression_no_store(parameters);
                self.context.inference_flags.set(
                    InferenceFlags::IN_TYPE_EXPRESSION,
                    previously_in_type_expression,
                );
                self.context.inference_flags.set(
                    InferenceFlags::ALLOW_PARAMSPEC_TYPE_EXPR,
                    previously_allowed_paramspec,
                );
                if let Type::TypeVar(tvar) = parameters_type
                    && tvar.is_paramspec(self.db())
                {
                    return Some(Parameters::paramspec(db, tvar));
                }
                // `Callable[dynamic, R]` accepts any arguments, where `...` accepts none
                if parameters_type.resolve_type_alias(db) == Type::any()
                    && self.gradual_reading().is_explicit()
                {
                    self.store_expression_type(parameters, parameters_type);
                    return Some(Parameters::gradual_form());
                }
                if parameters_type == Type::Dynamic(DynamicType::InvalidConcatenateUnknown) {
                    // Avoid emitting a confusing error here saying that the first argument to
                    // `Callable` must be "Concatenate, `...`, a parameter list or a ParamSpec"
                    // if the first argument *was* in fact `Concatenate` -- it was just used
                    // incorrectly. We'll have emitted an error elsewhere about the invalid use.
                    return Some(Parameters::unknown());
                }
            }
            ast::Expr::StringLiteral(string) => {
                if let Some(parsed) =
                    parse_string_annotation(&self.context, self.inference_flags(), string)
                {
                    self.string_annotations
                        .insert(ruff_python_ast::ExprRef::StringLiteral(string).into());
                    let node_key = self.enclosing_node_key(string.into());

                    let previous_deferred_state = self.replace_deferred_state(
                        DeferredExpressionState::InStringAnnotation(node_key),
                    );
                    let result = matches!(
                        parsed.expr(),
                        ast::Expr::Name(_) | ast::Expr::Attribute(_) | ast::Expr::Subscript(_)
                    )
                    .then(|| self.infer_callable_parameter_types(parsed.expr()));
                    self.deferred_state = previous_deferred_state;

                    if let Some(result) = result {
                        return result;
                    }
                }
            }
            _ => {}
        }
        if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, parameters) {
            let diag = builder.into_diagnostic(format_args!(
                "The first argument to `Callable` must be either a list of types, \
                ParamSpec, Concatenate, or `...`",
            ));
            diagnostic::add_type_expression_reference_link(diag);
        }
        None
    }

    /// Infer the parameter types represented by a `typing.Concatenate` special form.
    pub(super) fn infer_concatenate_special_form(
        &mut self,
        subscript: &ast::ExprSubscript,
    ) -> Parameters<'db> {
        let db = self.db();
        let previous_concatenate_context = self
            .context
            .inference_flags
            .replace(InferenceFlags::IN_VALID_CONCATENATE_CONTEXT, false);

        let arguments_slice = &*subscript.slice;
        let arguments = if let ast::Expr::Tuple(tuple) = arguments_slice
            && !tuple.is_anon_named_tuple
        {
            &*tuple.elts
        } else {
            std::slice::from_ref(arguments_slice)
        };

        let (last_arg, prefix_args) = match arguments.split_last() {
            Some((last_arg, prefix_args)) if !prefix_args.is_empty() => (last_arg, prefix_args),
            _ => {
                if !self.in_string_annotation() {
                    for argument in arguments {
                        self.infer_expression(argument, TypeContext::default());
                    }
                }
                if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, subscript) {
                    builder.into_diagnostic(format_args!(
                        "`typing.Concatenate` requires at least 2 arguments when used in a \
                        type expression (got {})",
                        arguments.len()
                    ));
                }
                if arguments_slice.is_tuple_expr() {
                    self.store_expression_type(arguments_slice, Type::unknown());
                }
                return Parameters::gradual_form();
            }
        };

        let previously_allowed_paramspec = self
            .context
            .inference_flags
            .replace(InferenceFlags::ALLOW_PARAMSPEC_TYPE_EXPR, false);
        let prefix_params: Vec<Parameter<'db>> = prefix_args
            .iter()
            .flat_map(|arg| -> Vec<Parameter<'db>> {
                // basedpython: tuples and parameter lists are equivalent —
                // a parenthesized tuple in `Concatenate`'s prefix expands
                // into individual positional parameters
                if let ast::Expr::Tuple(tuple) = arg
                    && tuple.parenthesized
                {
                    return tuple
                        .elts
                        .iter()
                        .map(|elt| {
                            let ty = match elt {
                                ast::Expr::Named(named) => self.infer_type_expression(&named.value),
                                _ => self.infer_type_expression(elt),
                            };
                            Parameter::positional_only(None).with_annotated_type(ty)
                        })
                        .collect();
                }
                vec![
                    Parameter::positional_only(None)
                        .with_annotated_type(self.infer_type_expression(arg)),
                ]
            })
            .collect();
        self.context.inference_flags.set(
            InferenceFlags::ALLOW_PARAMSPEC_TYPE_EXPR,
            previously_allowed_paramspec,
        );

        let parameters = self
            .infer_concatenate_tail(last_arg)
            .map(|tail| match tail {
                // `...` leaves the parameters after the prefix unknown, and no call satisfies
                // every list they could be
                ConcatenateTail::Gradual
                    if last_arg.is_ellipsis_literal_expr()
                        && self.gradual_reading().is_explicit() =>
                {
                    Parameters::top_after(prefix_params)
                }
                tail => Parameters::concatenate(db, prefix_params, tail),
            });

        if arguments_slice.is_tuple_expr() {
            // TODO: What type to store for the argument slice in `Concatenate` because
            // `Parameters` is not a `Type` variant?
            self.store_expression_type(arguments_slice, Type::unknown());
        }

        let result = parameters.unwrap_or_else(Parameters::unknown);

        self.context.inference_flags.set(
            InferenceFlags::IN_VALID_CONCATENATE_CONTEXT,
            previous_concatenate_context,
        );
        result
    }

    /// Infer the last argument to a `typing.Concatenate` special form, which can be either `...`
    /// (for gradual typing), a `ParamSpec` type variable, or a string annotation that evaluates to
    /// a `ParamSpec` type variable.
    fn infer_concatenate_tail(&mut self, expr: &ast::Expr) -> Option<ConcatenateTail<'db>> {
        match expr {
            ast::Expr::EllipsisLiteral(_) => Some(ConcatenateTail::Gradual),
            ast::Expr::Name(_) | ast::Expr::Attribute(_) => {
                if expr.as_name_expr().is_some_and(ast::ExprName::is_invalid) {
                    return None;
                }
                let previously_allowed_paramspec = self
                    .context
                    .inference_flags
                    .replace(InferenceFlags::ALLOW_PARAMSPEC_TYPE_EXPR, true);
                let previously_in_type_expression = self
                    .context
                    .inference_flags
                    .replace(InferenceFlags::IN_TYPE_EXPRESSION, true);
                let expr_type = self.infer_type_expression_no_store(expr);
                self.context.inference_flags.set(
                    InferenceFlags::IN_TYPE_EXPRESSION,
                    previously_in_type_expression,
                );
                self.context.inference_flags.set(
                    InferenceFlags::ALLOW_PARAMSPEC_TYPE_EXPR,
                    previously_allowed_paramspec,
                );
                // `Concatenate[int, dynamic]` ends in a gradual list, as `Callable[dynamic, R]` is one
                if expr_type.resolve_type_alias(self.db()) == Type::any()
                    && self.gradual_reading().is_explicit()
                {
                    self.store_expression_type(expr, expr_type);
                    return Some(ConcatenateTail::Gradual);
                }
                let Type::TypeVar(typevar) = expr_type else {
                    // `Concatenate` *is* allowed inside `Concatenate`, so avoid emitting here a diagnostic
                    // saying that the argument is invalid if the inner type is an invalid use of the
                    // `Concatenate` special form (we'll already have complained about the invalid use
                    // elsewhere)
                    if expr_type != Type::Dynamic(DynamicType::InvalidConcatenateUnknown) {
                        report_invalid_concatenate_last_arg(&self.context, expr, expr_type);
                    }
                    return None;
                };
                if !typevar.is_parameter_pack(self.db()) {
                    report_invalid_concatenate_last_arg(&self.context, expr, expr_type);
                    return None;
                }
                Some(ConcatenateTail::ParamSpec(typevar))
            }
            ast::Expr::StringLiteral(string) => {
                let Some(parsed) =
                    parse_string_annotation(&self.context, self.inference_flags(), string)
                else {
                    report_invalid_concatenate_last_arg(&self.context, expr, Type::unknown());
                    return None;
                };

                self.string_annotations
                    .insert(ruff_python_ast::ExprRef::StringLiteral(string).into());
                let node_key = self.enclosing_node_key(string.into());

                if !matches!(
                    parsed.expr(),
                    ast::Expr::Name(_) | ast::Expr::Attribute(_) | ast::Expr::Subscript(_)
                ) {
                    report_invalid_concatenate_last_arg(&self.context, expr, Type::unknown());
                    return None;
                }

                let previous_deferred_state = self
                    .replace_deferred_state(DeferredExpressionState::InStringAnnotation(node_key));
                let result = self.infer_concatenate_tail(parsed.expr());
                self.deferred_state = previous_deferred_state;

                result
            }
            _ => {
                let ty = self.infer_type_expression(expr);
                if ty != Type::Dynamic(DynamicType::InvalidConcatenateUnknown) {
                    report_invalid_concatenate_last_arg(&self.context, expr, ty);
                }
                None
            }
        }
    }

    /// Check whether a type variable can be used in the current type expression.
    ///
    /// Unbound variables fall back to `Unknown`. Bound variables retain their type so that an
    /// invalid scope does not also make `Callable[P, R]` or `tuple[*Ts]` appear malformed.
    fn check_type_variable_scope(&self, expression: &ast::Expr, ty: Type<'db>) -> Type<'db> {
        let db = self.db();
        if let Type::TypeVar(typevar) = ty
            && !typevar.typevar(db).is_self(db)
            && self
                .inference_flags()
                .contains(InferenceFlags::IN_INIT_RECEIVER_ANNOTATION)
            && let Some(owner) = typevar.binding_context(db).definition()
            && Some(owner) != self.typevar_binding_context
            && let Some(builder) = self
                .context
                .report_lint(&INVALID_INIT_TYPE_VARIABLE, expression)
        {
            let mut diagnostic = builder.into_diagnostic(format_args!(
                "First parameter of `__init__` cannot use type variable `{}` from an outer scope",
                typevar.name(db)
            ));
            diagnostic.set_concise_message(format_args!(
                "First parameter of `__init__` cannot use type variable `{}` from an outer scope",
                typevar.name(db)
            ));
            diagnostic.set_primary_annotation_message(format_args!(
                "`{}` used in the first parameter's annotation here",
                typevar.name(db)
            ));
            let owner_span = match binding_type(db, owner) {
                Type::ClassLiteral(class) => Some(class.header_span(db)),
                Type::FunctionLiteral(function) => Some(function.spans(db).signature),
                _ => None,
            };
            if let Some(owner_span) = owner_span {
                diagnostic.annotate(Annotation::secondary(owner_span).message(format_args!(
                    "`{}` is bound to this enclosing scope",
                    typevar.name(db)
                )));
            }
            diagnostic.info(
                "Using type variables from an outer scope can make the constructed type ambiguous",
            );
            diagnostic.help(
                "Use a type variable scoped to `__init__`, or omit the first parameter's annotation",
            );
            diagnostic
                .info("See https://typing.python.org/en/latest/spec/constructors.html#init-method");
        }

        // Legacy aliases introduce independent type parameters. PEP 695 aliases can instead
        // capture their enclosing class's parameters.
        if let Type::TypeVar(typevar) = ty
            && self
                .inference_flags()
                .contains(InferenceFlags::IN_TYPE_ALIAS)
            && self.typevar_binding_context.is_some_and(|definition| {
                matches!(definition.kind(db), DefinitionKind::AnnotatedAssignment(_))
            })
            && let Some(owner) = typevar.binding_context(db).definition()
            && matches!(owner.kind(db), DefinitionKind::Class(_))
        {
            self.report_invalid_type_expression(
                expression,
                format_args!(
                    "Type alias cannot capture class-scoped type variable `{}`",
                    typevar.name(db)
                ),
            );
            return ty;
        }

        let Type::KnownInstance(KnownInstanceType::TypeVar(typevar)) = ty else {
            return ty;
        };
        // In a PEP 695 pack default, an earlier parameter of the same generic can still
        // appear as its declaration object. A parameter declared elsewhere is out of scope.
        let unbound_in_pack_default = match self.region {
            InferenceRegion::Deferred(default)
                if matches!(default.kind(db), DefinitionKind::TypeVarTuple(_)) =>
            {
                typevar
                    .definition(db)
                    .is_some_and(|definition| definition.scope(db) != self.scope())
            }
            _ => false,
        };
        if !unbound_in_pack_default
            && !self
                .inference_flags()
                .contains(InferenceFlags::CHECK_UNBOUND_TYPEVARS)
        {
            return ty;
        }
        if let Some(builder) = self.context.report_lint(&UNBOUND_TYPE_VARIABLE, expression) {
            builder.into_diagnostic(format_args!(
                "Type variable `{name}` is not bound to any outer generic context",
                name = typevar.name(db)
            ));
        }
        Type::unknown()
    }
}

/// One element of a subscript slice that may or may not carry a variance
/// marker.
pub(super) struct VarianceSliceElement<'ast> {
    variance: Option<UseSiteVariance>,
    /// inner expression — for marker elements this is the unwrapped
    /// expression inside the marker; for non-marker elements the element
    /// itself.
    inner: &'ast ast::Expr,
}

/// The type an unpack target (`*T` or `Unpack[T]`) splices in, or `None` if `ty`
/// is not a valid target.
///
/// A type alias is resolved first, so `type A = tuple[int, str]` unpacks exactly
/// as the tuple it names does. The resolved type is what gets returned, since it
/// is the spliced elements the caller needs.
fn unpack_target<'db>(db: &'db dyn crate::Db, ty: Type<'db>) -> Option<Type<'db>> {
    let resolved = ty.resolve_type_alias(db);
    let is_target = resolved.exact_tuple_instance_spec(db).is_some()
        || resolved.is_typevartuple_or_instance(db);
    is_target.then_some(resolved)
}

/// basedpython: map the attribute name of `float.inf` / `float.nan` to its
/// `f64` value, or `None` for any other attribute
fn basedpython_float_constant(attr: &ast::Identifier) -> Option<f64> {
    match attr.as_str() {
        "inf" => Some(f64::INFINITY),
        "nan" => Some(f64::NAN),
        _ => None,
    }
}

/// If `slice` contains at least one use-site variance marker, return the
/// flat list of slice elements with their variance and inner expression.
/// Returns `None` if no element is variance-marked.
pub(super) fn use_site_variance_slice_elements(
    slice: &ast::Expr,
) -> Option<Vec<VarianceSliceElement<'_>>> {
    let elements: Vec<&ast::Expr> = match slice {
        ast::Expr::Tuple(t)
            if !t.parenthesized && !t.is_anon_named_tuple && !t.is_anon_named_tuple_value =>
        {
            t.elts.iter().collect()
        }
        other => vec![other],
    };
    let mut any_marker = false;
    let mapped: Vec<VarianceSliceElement<'_>> = elements
        .into_iter()
        .map(|elt| {
            if let Some((variance, inner)) = use_site_variance_marker(elt) {
                any_marker = true;
                VarianceSliceElement {
                    variance: Some(variance),
                    inner,
                }
            } else {
                VarianceSliceElement {
                    variance: None,
                    inner: elt,
                }
            }
        })
        .collect();
    if any_marker { Some(mapped) } else { None }
}

/// Build the projected class type for `value_ty[slice...]` where at least one
/// slice element carries a use-site variance marker. Returns the outer class
/// specialized with the slice's types and tagged with per-typevar projections
/// so downstream member access can apply kotlin-style variance restrictions.
/// `None` if the outer is not a class.
pub(super) fn resolve_use_site_variance_class<'db, 'ast>(
    db: &'db dyn crate::Db,
    value_ty: Type<'db>,
    elements: &[VarianceSliceElement<'ast>],
    mut infer_inner: impl FnMut(&'ast ast::Expr) -> Type<'db>,
) -> Option<ClassType<'db>> {
    let Type::ClassLiteral(class_literal) = value_ty else {
        // variance keywords on a non-class outer — infer inners for
        // diagnostics and bail.
        for element in elements {
            let _ = infer_inner(element.inner);
        }
        return None;
    };
    let arg_types: Vec<Type<'db>> = elements.iter().map(|elt| infer_inner(elt.inner)).collect();
    let projections: Vec<Option<UseSiteVariance>> =
        elements.iter().map(|elt| elt.variance).collect();
    let class_type = class_literal.apply_specialization(db, |generic_context| {
        let n = generic_context.len(db);
        if arg_types.len() == n {
            let spec = generic_context.specialize(db, arg_types.as_slice());
            spec.with_projections(db, projections.clone().into_boxed_slice())
        } else {
            generic_context.specialize(db, vec![Type::unknown(); n].as_slice())
        }
    });
    Some(class_type)
}

/// The instance type a variance-marked subscript denotes in a type expression.
/// Falls back to `Unknown` if the outer is not a class.
fn resolve_use_site_variance<'db, 'ast>(
    db: &'db dyn crate::Db,
    env: &ProgramEnvironment<'db>,
    value_ty: Type<'db>,
    elements: &[VarianceSliceElement<'ast>],
    infer_inner: impl FnMut(&'ast ast::Expr) -> Type<'db>,
) -> Type<'db> {
    match resolve_use_site_variance_class(db, value_ty, elements, infer_inner) {
        Some(class_type) => Type::instance(db, env, class_type),
        None => Type::unknown(),
    }
}

/// basedpython: whether `expr` is a place a narrowing predicate annotation can name — a
/// bare name, or an attribute chain rooted at one (`self.data`).
fn is_narrowing_predicate_place(expr: &ast::Expr) -> bool {
    match expr {
        ast::Expr::Name(_) => true,
        ast::Expr::Attribute(attribute) => is_narrowing_predicate_place(&attribute.value),
        _ => false,
    }
}

/// basedpython: one end of a `LiteralRange[start, stop]` as written, before it is checked against
/// what a range can spell
#[derive(Copy, Clone, Debug)]
enum RangeEnd {
    /// `None`
    Open,
    /// an int literal up to the size of a `u64`, which may lie past `i64`
    Closed(i128),
    /// an int literal past `u64`, which no end can be
    OutOfRange,
}

/// Whether `X[...]` contributes the elements of a tuple where `value` is the type of `X`, as
/// `Unpack` and `Repeating` do
fn is_unpack_form(value: Type<'_>) -> bool {
    matches!(
        value,
        Type::SpecialForm(SpecialFormType::Unpack | SpecialFormType::Repeating)
    )
}
