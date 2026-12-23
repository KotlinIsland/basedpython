use std::cell::Cell;

use itertools::{Either, EitherOrBoth, Itertools};
use ruff_db::diagnostic::{Annotation, Diagnostic, Span};
use ruff_db::parsed::parsed_module;
use ruff_db::source::source_text;
use ruff_python_ast::helpers::{ParameterField, is_dotted_name, is_top_star_marker};
use ruff_python_ast::{self as ast, ArgOrKeyword, CallableParameterModifiers, ExprContext};
use ruff_text_size::Ranged;
use ty_module_resolver::file_to_module;

use super::fluid::FluidWidening;
use super::post_inference::type_param_validation::check_no_default_after_typevar_tuple;
use super::{DeferredExpressionState, TypeHoles, TypeInferenceBuilder};
use crate::place::{DefinedPlace, Definedness, Place};
use crate::place_load::ConstraintKeys;
use crate::types::call::Argument;
use crate::types::call::CallErrorKind;
use crate::types::call::bind::CallableDescription;
use crate::types::constraints::ConstraintSetBuilder;
use crate::types::dedicated::django;
use crate::types::diagnostic::{
    INVALID_ARGUMENT_TYPE, INVALID_ASSIGNMENT, INVALID_TYPE_ARGUMENTS, INVALID_TYPE_FORM,
    INVALID_TYPED_DICT_KEY, NEGATIVE_QUERYSET_INDEX, NOT_CALLABLE, NOT_SUBSCRIPTABLE,
    POSSIBLY_MISSING_IMPLICIT_CALL, TypedDictDeleteErrorKind, report_applications_not_evaluated,
    report_cannot_delete_typed_dict_key, report_invalid_arguments_to_annotated,
    report_not_subscriptable, typed_dict_subscript_key_lint,
};
use crate::types::dict::dict_literal_key_value_types;
use crate::types::generics::{GenericContext, bind_typevar};
use crate::types::infer::builder::type_expression::{
    resolve_use_site_variance_class, use_site_variance_slice_elements,
};
use crate::types::infer::builder::{ArgExpr, ArgumentsIter, MultiInferenceGuard};
use crate::types::infer::{InferenceFlags, TypeExpressionFlags};
use crate::types::match_type::{MatchTypeOutcome, evaluate_match_type};
use crate::types::regex;
use crate::types::runtime_reads::RuntimeReadSite;
use crate::types::special_form::AliasSpec;
use crate::types::subscript::{
    DunderMethod, LegacyGenericOrigin, SubscriptError, SubscriptErrorKind, SubscriptedType,
};
use crate::types::template::{Written, WrittenType};
use crate::types::tuple::{Tuple, TupleSpecBuilder, TupleType, VariableSegment};
use crate::types::type_arguments::{
    TypeArgumentError, TypeArgumentParameter, TypeArgumentSlot, bind_type_arguments,
    type_argument_nodes,
};
use crate::types::typed_dict::{
    TypedDictAssignmentKind, TypedDictExtraItems, TypedDictField, TypedDictKeyAssignment,
};
use crate::types::typevar::pack_bound_violation;
use crate::types::typevar::{BindingContext, TypeVarKind, TypeVarSet};
use crate::types::{
    ApplySpecialization, BoundTypeVarInstance, CallArguments, CallDunderError, CallableBinding,
    ClassType, CycleDetector, DisplaySettings, DynamicType, InternedType, KnownClass,
    KnownInstanceType, LintDiagnosticGuard, MemberLookupPolicy, Parameter, Parameters,
    SpecialFormType, StaticClassLiteral, Type, TypeAliasType, TypeContext, TypeMapping,
    TypeVarBoundOrConstraints, UnionType, UnionTypeInstance, any_over_type,
};
use crate::{Db, FxOrderSet, ProgramEnvironment};
use ty_python_core::definition::Definition;
use ty_python_core::scope::FileScopeId;
use ty_python_core::{SemanticIndex, place_table};

/// basedpython: the elements of a subscript that carries at least one keyword
/// field (`x[a, z=1]`). `None` for every all-positional subscript, which is
/// ordinary python and keeps its ordinary meaning.
///
/// The parser spells a keyword field as a named expression whose target is an
/// [`ast::ExprContext::Invalid`] name.
fn keyword_subscript_elements(subscript: &ast::ExprSubscript) -> Option<&[ast::Expr]> {
    let elements = match subscript.slice.as_ref() {
        ast::Expr::Tuple(tuple) if !tuple.parenthesized => &*tuple.elts,
        single => std::slice::from_ref(single),
    };
    elements
        .iter()
        .any(|element| matches!(element, ast::Expr::Named(named) if named.label().is_some()))
        .then_some(elements)
}

/// Given a string literal or a union of string literals, return an iterator over the contained
/// strings, or `None` if the type is neither.
fn string_literal_values<'db>(
    db: &'db dyn Db,
    ty: Type<'db>,
) -> Option<impl Iterator<Item = &'db str> + 'db> {
    if let Some(literal) = ty.as_string_literal() {
        Some(Either::Left(std::iter::once(literal.value(db))))
    } else {
        let elements = ty.as_union()?.elements(db);
        elements
            .iter()
            .all(|ty| ty.as_string_literal().is_some())
            .then(|| {
                Either::Right(
                    elements
                        .iter()
                        .filter_map(|ty| ty.as_string_literal().map(|lit| lit.value(db))),
                )
            })
    }
}

/// Points a diagnostic at where `typevar` was declared.
fn add_typevar_definition<'db>(
    db: &'db dyn Db,
    diagnostic: &mut Diagnostic,
    typevar: BoundTypeVarInstance<'db>,
) {
    let Some(definition) = typevar.typevar(db).definition(db) else {
        return;
    };
    let file = definition.file(db);
    let module = parsed_module(db, crate::types::context::chosen_python_file(db, file)).load(db);
    let range = definition.focus_range(db, &module).range();
    diagnostic.annotate(
        Annotation::secondary(Span::from(file).with_range(range))
            .message("Type variable defined here"),
    );
}

/// The type arguments already bound to the type parameters that precede the one being checked.
///
/// A type parameter's bound may name one that precedes it, so it has to be read with those
/// arguments substituted in. Both specialization pipelines build their argument list in
/// declaration order, so the prefix is whatever they have accumulated when the check runs.
#[derive(Clone, Copy)]
struct TypeArgumentPrefix<'a, 'db> {
    /// `None` when what is specialized declares no type parameters, and so has no preceding
    /// one a bound could name
    generic_context: Option<GenericContext<'db>>,
    provided: &'a [Option<Type<'db>>],
}

impl<'db> TypeArgumentPrefix<'_, 'db> {
    fn substitute(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        ty: Option<Type<'db>>,
    ) -> Option<Type<'db>> {
        let ty = ty?;
        let Some(generic_context) = self.generic_context else {
            return Some(ty);
        };
        if !ty.has_typevar(db, env) {
            return Some(ty);
        }
        let types = generic_context.provided_prefix(db, self.provided);
        Some(ty.apply_type_mapping(
            db,
            env,
            &TypeMapping::ApplySpecialization(ApplySpecialization::Partial {
                generic_context,
                types: &types,
            }),
            TypeContext::default(),
        ))
    }
}

enum ExplicitSpecializationError {
    InvalidParamSpec,
    ParamSpecForTypeVar,
    UnsatisfiedBound,
    UnsatisfiedConstraints,
    /// These two errors override the errors above, causing all specializations to be `Unknown`.
    MissingTypeVars,
    TooManyArguments,
    /// This error overrides the errors above, causing the type itself to be `Unknown`.
    NonGeneric,
}

impl<'db, 'ast> TypeInferenceBuilder<'db, 'ast> {
    /// basedpython: checks a variadic pack's specialization against its declared upper bound,
    /// reporting on `node`. Returns whether the bound was violated.
    fn check_pack_bound(
        &mut self,
        typevar: BoundTypeVarInstance<'db>,
        provided: Type<'db>,
        node: impl Ranged,
    ) -> bool {
        let env = self.program_environment();
        let db = self.db();
        let Some(violation) = pack_bound_violation(
            db,
            env,
            typevar,
            provided,
            &ConstraintSetBuilder::new(),
            TypeVarSet::None,
        ) else {
            return false;
        };
        if let Some(builder) = self.context.report_lint(&INVALID_TYPE_ARGUMENTS, node) {
            let mut diagnostic = builder.into_diagnostic(violation.message(db, env, typevar));
            add_typevar_definition(db, &mut diagnostic, typevar);
            violation.attach_context(db, env, typevar, &mut diagnostic);
        }
        true
    }

    /// Checks one explicit type argument against the bounds and constraints its type variable
    /// declares, reporting on `node`. Returns how it failed, or `None` when it satisfies them.
    ///
    /// A type argument is bound to a type variable by two pipelines — the positional one and
    /// basedpython's keyword/separator one (`A[T=int]`, `A[int, foo=str]`, and any subscript of
    /// a context that has a `/` or a bare `*`) — and a type variable's bound does not stop
    /// applying because the argument that fills it was written by name.
    ///
    /// A variadic pack is checked by [`Self::check_pack_bound`] instead: its bound reads
    /// element-wise or whole-pack depending on its star count, and neither is the check here,
    /// which would compare the packed tuple against an element bound and always fail.
    fn check_type_argument_bounds(
        &mut self,
        typevar: BoundTypeVarInstance<'db>,
        provided_type: Type<'db>,
        node: impl Ranged + Copy,
        prefix: TypeArgumentPrefix<'_, 'db>,
    ) -> Option<ExplicitSpecializationError> {
        let env = self.program_environment();
        let db = self.db();
        let constraints = ConstraintSetBuilder::new();

        // TODO consider just accepting the given specialization without checking
        // against bounds/constraints, but recording the expression for deferred
        // checking at end of scope. This would avoid a lot of cycles caused by eagerly
        // doing assignment checks here.
        let (bound_or_constraints, lower_bound) = self.type_argument_bounds(typevar, prefix);
        let provided_type = if lower_bound.is_some() || bound_or_constraints.is_some() {
            // Defaults such as `Box[T]` may be inferred before `T` has a binding context.
            // Bind only the copy used for validation, so the original default can later
            // be bound to each generic that uses it.
            provided_type.apply_type_mapping(
                db,
                env,
                &TypeMapping::BindLegacyTypevars(BindingContext::Synthetic(env.program(db))),
                TypeContext::default(),
            )
        } else {
            provided_type
        };

        // basedpython: a bound range `T: Lower..Upper` also puts a floor under the argument,
        // so check that end before the upper end below
        if let Some(lower_bound) = lower_bound
            && lower_bound
                .when_assignable_to(
                    db,
                    env,
                    provided_type,
                    constraints.unlimited(),
                    TypeVarSet::None,
                )
                .is_never_satisfied(db, env, TypeVarSet::None)
        {
            if let Some(builder) = self.context.report_lint(&INVALID_TYPE_ARGUMENTS, node) {
                let mut diagnostic = builder.into_diagnostic(format_args!(
                    "Type `{}` does not satisfy lower bound `{}` of type variable `{}`",
                    provided_type.display(db, env),
                    lower_bound.display(db, env),
                    typevar.identity(db).display(db),
                ));
                add_typevar_definition(db, &mut diagnostic, typevar);
                lower_bound
                    .assignability_error_context(db, env, provided_type)
                    .attach_to(db, env, &mut diagnostic);
            }
            return Some(ExplicitSpecializationError::UnsatisfiedBound);
        }

        match bound_or_constraints {
            Some(TypeVarBoundOrConstraints::UpperBound(bound)) => {
                // basedpython: a `_` before this argument, in the bound, may still be given one that
                // satisfies it
                let open = GenericContext::of_holes(db, env, bound)
                    .map_or(TypeVarSet::None, |holes| holes.inferable_typevars(db));
                if provided_type
                    .when_assignable_to(db, env, bound, constraints.unlimited(), open)
                    .is_never_satisfied(db, env, open)
                {
                    if let Some(builder) = self.context.report_lint(&INVALID_TYPE_ARGUMENTS, node) {
                        let mut diagnostic = builder.into_diagnostic(format_args!(
                            "Type `{}` is not assignable to upper bound `{}` \
                                of type variable `{}`",
                            provided_type.display(db, env),
                            bound.display(db, env),
                            typevar.identity(db).display(db),
                        ));
                        add_typevar_definition(db, &mut diagnostic, typevar);
                        provided_type
                            .assignability_error_context(db, env, bound)
                            .attach_to(db, env, &mut diagnostic);
                    }
                    return Some(ExplicitSpecializationError::UnsatisfiedBound);
                }
                None
            }
            Some(TypeVarBoundOrConstraints::Constraints(typevar_constraints)) => {
                // TODO: this is wrong, the given specialization needs to be assignable
                // to _at least one_ of the individual constraints, not to the union of
                // all of them. `int | str` is not a valid specialization of a typevar
                // constrained to `(int, str)`.
                if provided_type
                    .when_assignable_to(
                        db,
                        env,
                        typevar_constraints.as_type(db, env),
                        constraints.unlimited(),
                        TypeVarSet::None,
                    )
                    .is_never_satisfied(db, env, TypeVarSet::None)
                {
                    if let Some(builder) = self.context.report_lint(&INVALID_TYPE_ARGUMENTS, node) {
                        let mut diagnostic = builder.into_diagnostic(format_args!(
                            "Type `{}` does not satisfy constraints `{}` of type variable `{}`",
                            provided_type.display(db, env),
                            typevar_constraints
                                .elements(db)
                                .iter()
                                .map(|c| c.display(db, env))
                                .format("`, `"),
                            typevar.identity(db).display(db),
                        ));
                        add_typevar_definition(db, &mut diagnostic, typevar);
                    }
                    return Some(ExplicitSpecializationError::UnsatisfiedConstraints);
                }
                None
            }
            None => None,
        }
    }

    pub(super) fn typed_dict_key_expected_type(&self, ty: Type<'db>) -> Option<Type<'db>> {
        struct TypedDictKeyExpectedType;
        type TypedDictKeyExpectedTypeVisitor<'db> =
            CycleDetector<'db, TypedDictKeyExpectedType, Type<'db>, Option<Type<'db>>, 3>;

        fn imp<'db>(
            db: &'db dyn Db,
            env: &ProgramEnvironment<'db>,
            ty: Type<'db>,
            visitor: &TypedDictKeyExpectedTypeVisitor<'db>,
        ) -> Option<Type<'db>> {
            match ty {
                Type::TypedDict(typed_dict) => {
                    if typed_dict.explicit_extra_items(db).is_some() {
                        return Some(KnownClass::Str.to_instance(db, env));
                    }
                    let keys = typed_dict
                        .items(db)
                        .keys()
                        .map(|key| Type::string_literal(db, key))
                        .collect_vec();
                    (!keys.is_empty()).then(|| UnionType::from_elements(db, env, keys))
                }
                Type::Union(union) => {
                    let keys = union
                        .elements(db)
                        .iter()
                        .filter_map(|element| imp(db, env, *element, visitor))
                        .collect_vec();
                    (!keys.is_empty()).then(|| UnionType::from_elements(db, env, keys))
                }
                Type::Intersection(intersection) => {
                    let keys = intersection
                        .positive(db)
                        .iter()
                        .filter_map(|element| imp(db, env, *element, visitor))
                        .collect_vec();
                    (!keys.is_empty()).then(|| UnionType::from_elements(db, env, keys))
                }
                Type::TypeAlias(_) | Type::Recursive(_) => {
                    visitor.visit(db, ty, || imp(db, env, ty.resolve_type_alias(db), visitor))
                }
                _ => None,
            }
        }
        let db = self.db();

        imp(
            db,
            self.program_environment(),
            ty,
            &TypedDictKeyExpectedTypeVisitor::default(),
        )
    }

    fn store_typed_dict_key_expected_type(&mut self, slice: &ast::Expr, value_ty: Type<'db>) {
        if let Some(expected_key_ty) = self.typed_dict_key_expected_type(value_ty) {
            self.store_expected_type(slice, expected_key_ty);
        }
    }

    pub(super) fn infer_subscript_expression(
        &mut self,
        subscript: &ast::ExprSubscript,
        tcx: TypeContext<'db>,
    ) -> Type<'db> {
        let ast::ExprSubscript {
            value,
            slice,
            range: _,
            node_index: _,
            ctx,
            is_typeof: _,
            is_type_decoration: _,
        } = subscript;

        match ctx {
            ExprContext::Load => self
                .infer_subscript_load(subscript, tcx)
                .unwrap_or_else(|recovery_ty| recovery_ty),
            ExprContext::Store => {
                let value_ty = self.infer_expression(value, TypeContext::default());
                self.store_typed_dict_key_expected_type(slice, value_ty);
                let slice_ty = self.infer_expression(slice, TypeContext::default());
                let _ = self.infer_subscript_expression_types(
                    subscript,
                    value_ty,
                    slice_ty,
                    *ctx,
                    TypeContext::default(),
                );
                Type::Never
            }
            ExprContext::Del => {
                let value_ty = self.infer_expression(value, TypeContext::default());
                self.store_typed_dict_key_expected_type(slice, value_ty);
                let slice_ty = self.infer_expression(slice, TypeContext::default());
                self.validate_subscript_deletion(subscript, value_ty, slice_ty);
                Type::Never
            }
            ExprContext::Invalid => {
                let value_ty = self.infer_expression(value, TypeContext::default());
                let slice_ty = self.infer_expression(slice, TypeContext::default());
                let _ = self.infer_subscript_expression_types(
                    subscript,
                    value_ty,
                    slice_ty,
                    *ctx,
                    TypeContext::default(),
                );
                Type::unknown()
            }
        }
    }

    /// Infer a subscript load, returning its inferred type when the subscription succeeds.
    ///
    /// If the subscription fails, report the error and return the type that should be used to
    /// continue inference. This recovery type may be `Unknown` or, for example, the return type of
    /// `__getitem__` when its arguments are invalid. Keeping it separate from a successful result
    /// lets augmented assignments check their right-hand side without attempting a failed store.
    pub(super) fn infer_subscript_load(
        &mut self,
        subscript: &ast::ExprSubscript,
        tcx: TypeContext<'db>,
    ) -> Result<Type<'db>, Type<'db>> {
        let value_ty = self.infer_expression(&subscript.value, TypeContext::default());

        // basedpython: `F[int]` where `F` is a `type def` is a *type* expression form.
        // used as a value it has no runtime meaning — the declaration is erased by the
        // transpiler, so the emitted python would raise `NameError`
        if value_ty.is_type_fn(self.db()) {
            self.infer_expression(&subscript.slice, TypeContext::default());
            if let Some(builder) = self
                .context
                .report_lint(&crate::types::diagnostic::INVALID_TYPE_FORM, subscript)
            {
                builder.into_diagnostic(
                    "a `type def` can only be applied in a type expression, not used as a value",
                );
            }
            return Err(Type::unknown());
        }

        // basedpython `a?.b[0]`: the `?.` short-circuit covers the subscript too, matching the
        // `None if a is None else a.b[0]` lowering, so index the present-receiver value and
        // let the `None` ride out to the end of the chain
        let (value_ty, in_chain) = self.basedpython_chain_receiver(&subscript.value, value_ty);

        if let Some(ty) = self.infer_type_def_subscript(value_ty, &subscript.slice) {
            return Ok(self.basedpython_chain_result(subscript, ty, in_chain));
        }

        // basedpython: what a written specialization's type arguments go on to be used for, and
        // what the names it is written with hold where it runs, is asked once the file is inferred
        if matches!(
            value_ty,
            Type::ClassLiteral(_) | Type::FunctionLiteral(_) | Type::BoundMethod(_)
        ) {
            self.record_runtime_read(RuntimeReadSite::Specialization {
                subscript: subscript.node_index.load(),
            });
        }

        // basedpython: the type arguments of a specialization written as a value — `list[F]()`,
        // `Alias = dict[str, F]`, `Foo[F]` among a class's bases — are read as deferred, as an
        // annotation is, so they may name a class the module binds further on: the transpiler
        // writes such a name as the forward reference python reads lazily
        let defer = self.is_basedpython_file()
            && crate::types::subscript::defers_type_arguments(self.db(), value_ty);
        let previous_states = defer.then(|| {
            let evaluated = self.replace_deferred_state(DeferredExpressionState::Deferred);
            let previous_evaluation = self.specialization_evaluation_state.replace(evaluated);
            (evaluated, previous_evaluation)
        });
        let loaded = self.infer_subscript_load_specialization(subscript, value_ty, tcx);
        if let Some((evaluated, previous_evaluation)) = previous_states {
            self.deferred_state = evaluated;
            self.specialization_evaluation_state = previous_evaluation;
            self.store_type_expression_flags(&*subscript.slice, TypeExpressionFlags::READ_DEFERRED);
        }
        let loaded = match loaded {
            Ok(loaded) => loaded,
            Err(specialized) => return Ok(specialized),
        };
        let ty = loaded.unwrap_or_else(|recovery_ty| recovery_ty);

        self.record_fluid_subscript_load(subscript, tcx);

        self.check_django_negative_index(subscript, value_ty);
        let ty = self.django_sliced_queryset(subscript, value_ty, ty);
        let ty = self
            .try_expression_type(&subscript.slice)
            .and_then(|index| {
                django::subscripted_row(self.db(), self.program_environment(), value_ty, index)
            })
            .unwrap_or(ty);

        // `m[1]` goes through `Match.__getitem__`, whose stub can only say
        // `AnyStr | None`; the pattern says which of the two it is
        let ty = self
            .refine_regex_subscript(value_ty, subscript)
            .unwrap_or(ty);

        let ty = self.basedpython_chain_result(subscript, ty, in_chain);
        loaded.map(|_| ty).map_err(|_| ty)
    }

    /// basedpython: a slice of a django queryset with a limit or an offset gives a sliced
    /// queryset (see [`django::sliced_queryset`])
    fn django_sliced_queryset(
        &self,
        subscript: &ast::ExprSubscript,
        value_ty: Type<'db>,
        ty: Type<'db>,
    ) -> Type<'db> {
        let ast::Expr::Slice(slice) = subscript.slice.as_ref() else {
            return ty;
        };
        let bound =
            |bound: Option<&ast::Expr>| bound.and_then(|bound| self.try_expression_type(bound));
        let bounds = [
            bound(slice.lower.as_deref()),
            bound(slice.upper.as_deref()),
            bound(slice.step.as_deref()),
        ];
        django::sliced_queryset(self.db(), self.program_environment(), value_ty, ty, bounds)
            .unwrap_or(ty)
    }

    /// django's `QuerySet.__getitem__` raises `ValueError` for a negative index, or a slice with a
    /// negative start or stop
    fn check_django_negative_index(&self, subscript: &ast::ExprSubscript, value_ty: Type<'db>) {
        let negative = |expression: &ast::Expr| {
            self.try_expression_type(expression)
                .and_then(Type::as_int_literal)
                .is_some_and(|value| value < 0)
        };
        let bound = match subscript.slice.as_ref() {
            ast::Expr::Slice(slice) => [slice.lower.as_deref(), slice.upper.as_deref()]
                .into_iter()
                .flatten()
                .find(|bound| negative(bound)),
            index => negative(index).then_some(index),
        };
        let Some(bound) = bound else {
            return;
        };
        if !django::subscripts_as_django_queryset(self.db(), self.program_environment(), value_ty) {
            return;
        }
        if let Some(builder) = self.context.report_lint(&NEGATIVE_QUERYSET_INDEX, bound) {
            builder.into_diagnostic("Negative indexing is not supported by django's `QuerySet`");
        }
    }

    /// the subscript `value_ty[...]` loads: `Err` with the result of re-specializing an implicit
    /// type alias, which is final, or `Ok` with the ordinary subscript's
    fn infer_subscript_load_specialization(
        &mut self,
        subscript: &ast::ExprSubscript,
        value_ty: Type<'db>,
        tcx: TypeContext<'db>,
    ) -> Result<Result<Type<'db>, Type<'db>>, Type<'db>> {
        // If we have an implicit type alias like `MyList = list[T]`, and if `MyList` is being
        // used in another implicit type alias like `Numbers = MyList[int]`, then we infer the
        // right hand side as a value expression, and need to handle the specialization here.
        if value_ty.is_generic_alias() {
            return Err(self.infer_explicit_type_alias_specialization(subscript, value_ty, false));
        }
        let loaded = self.infer_subscript_load_impl(value_ty, subscript, tcx);
        if loaded.is_ok()
            && let ast::Expr::Dict(dict) = subscript.value.as_ref()
            && let Some((_, values)) =
                dict_literal_key_value_types(self.db(), self.program_environment(), dict, |expr| {
                    self.expression_type(expr)
                })
        {
            return Ok(Ok(values));
        }
        Ok(loaded)
    }

    /// The type of `m[key]` for a `re.Match` whose capture groups are known.
    fn refine_regex_subscript(
        &self,
        value_ty: Type<'db>,
        subscript: &ast::ExprSubscript,
    ) -> Option<Type<'db>> {
        let env = self.program_environment();
        let db = self.db();
        let groups = regex::groups_of(db, value_ty)?;
        let any_str = regex::any_str_of(db, env, value_ty)?;
        let key = self.regex_group_key(&subscript.slice)?;
        match regex::group_type(db, env, groups, any_str, key) {
            Ok(ty) => Some(ty),
            Err(_) => {
                self.report_no_such_regex_group((&*subscript.slice).into(), key);
                Some(Type::unknown())
            }
        }
    }

    fn infer_subscript_load_impl(
        &mut self,
        value_ty: Type<'db>,
        subscript: &ast::ExprSubscript,
        tcx: TypeContext<'db>,
    ) -> Result<Type<'db>, Type<'db>> {
        let env = self.program_environment();
        let db = self.db();

        let ast::ExprSubscript {
            range: _,
            node_index: _,
            value: _,
            slice,
            ctx: _,
            is_typeof: _,
            is_type_decoration: _,
        } = subscript;

        self.store_typed_dict_key_expected_type(slice, value_ty);

        // basedpython use-site variance: `Container[in T]` projects reads
        // through T to `object` — the typevar appears in `__getitem__`'s
        // return (a covariant position), and a contravariantly-projected T
        // materializes to `object` there. We don't reject the read outright
        // (mirroring kotlin's `Container<in T>` where reads give `Any?`); the
        // returned `object` then forces narrower-typed targets to fail by
        // normal assignability rules.
        if instance_has_contravariant_projection(db, env, value_ty) {
            // still infer the slice to surface other diagnostics
            let _ = self.infer_expression(slice, TypeContext::default());
            return Err(Type::object());
        }

        let mut constraint_keys = ConstraintKeys::default();

        // If `value` is a valid reference, we attempt type narrowing by assignment.
        let source_place = (!value_ty.is_unknown())
            .then(|| self.source_place(ast::ExprRef::Subscript(subscript)))
            .flatten();
        {
            if let Some(expr) = &source_place {
                let (place, keys) = self.infer_place_load(expr, ast::ExprRef::Subscript(subscript));
                constraint_keys = keys;
                if let Place::Defined(DefinedPlace {
                    ty,
                    definedness: Definedness::AlwaysDefined,
                    ..
                }) = place.place
                {
                    // Even if we can obtain the subscript type based on the assignments, we still perform default type inference
                    // (to store the expression type and to report errors).
                    let slice_ty = self.infer_expression(slice, TypeContext::default());
                    return self
                        .infer_subscript_expression_types(
                            subscript,
                            value_ty,
                            slice_ty,
                            ExprContext::Load,
                            TypeContext::default(),
                        )
                        .map(|_| ty)
                        .map_err(|_| ty);
                }
            }
        }

        let tuple_generic_alias = |tuple: TupleType<'db>| Type::from(tuple.to_class_type(db));

        match value_ty {
            Type::ClassLiteral(class) => {
                // basedpython use-site variance in *value* position — the
                // `is` target of a parametric type test (`x is A[out int]`).
                // Produce the same projected specialization the annotation
                // form does, as a class object rather than an instance, so
                // the test resolves against the projection instead of losing
                // it to ordinary subscript inference
                if self.is_basedpython_file()
                    && let Some(elements) = use_site_variance_slice_elements(slice)
                {
                    let class_type =
                        resolve_use_site_variance_class(db, value_ty, &elements, |elt| {
                            self.infer_type_expression(elt)
                        });
                    return Ok(class_type.map_or_else(Type::unknown, Type::from));
                }

                // HACK ALERT: If we are subscripting a generic class, short-circuit the rest of the
                // subscript inference logic and treat this as an explicit specialization.
                // TODO: Move this logic into a custom callable, and update `find_name_in_mro` to return
                // this callable as the `__class_getitem__` method on `type`. That probably requires
                // updating all of the subscript logic below to use custom callables for all of the _other_
                // special cases, too.
                if class.is_tuple(db) {
                    return Ok(tuple_generic_alias(
                        self.infer_tuple_type_expression(subscript),
                    ));
                } else if class.is_known(db, KnownClass::Type) {
                    let argument_ty = self.infer_type_expression(slice);
                    return Ok(Type::KnownInstance(KnownInstanceType::TypeGenericAlias(
                        InternedType::new(db, argument_ty),
                    )));
                }

                if let Some(generic_context) = class.generic_context(db)
                    && let Some(class) = class.as_static()
                {
                    return Ok(self.infer_open_specialization(subscript, |builder| {
                        builder.infer_explicit_class_specialization(
                            subscript,
                            value_ty,
                            class,
                            generic_context,
                            Type::from,
                        )
                    }));
                }
            }
            Type::FunctionLiteral(function)
                if let Some(generic_context) = function.explicit_specialization_context(db) =>
            {
                return Ok(self.infer_open_specialization(subscript, |builder| {
                    builder.infer_explicit_function_specialization(
                        subscript,
                        value_ty,
                        generic_context,
                    )
                }));
            }
            // basedpython: a generic *method* is specialized through `obj.m[int]` just like a
            // free function. the explicit specialization applies to the underlying function and
            // re-wraps as a bound method. one with nothing to specialize falls through to the
            // ordinary non-subscriptable path
            Type::BoundMethod(bound_method)
                if let Some(generic_context) = bound_method.explicit_specialization_context(db) =>
            {
                return Ok(self.infer_open_specialization(subscript, |builder| {
                    builder.infer_explicit_function_specialization(
                        subscript,
                        value_ty,
                        generic_context,
                    )
                }));
            }
            Type::KnownInstance(KnownInstanceType::TypeAliasType(type_alias)) => {
                if let Some(generic_context) = type_alias.generic_context(db) {
                    return Ok(self.infer_explicit_type_alias_type_specialization(
                        subscript,
                        value_ty,
                        type_alias,
                        generic_context,
                        |alias| Type::KnownInstance(KnownInstanceType::TypeAliasType(alias)),
                    ));
                }
            }
            Type::SpecialForm(special_form) => match special_form {
                SpecialFormType::Tuple => {
                    return Ok(tuple_generic_alias(
                        self.infer_tuple_type_expression(subscript),
                    ));
                }
                SpecialFormType::Literal => match self.infer_literal_parameter_type(slice) {
                    Ok(result) => {
                        return Ok(Type::KnownInstance(KnownInstanceType::Literal(
                            InternedType::new(db, result),
                        )));
                    }
                    Err(nodes) => {
                        for node in nodes {
                            let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, node)
                            else {
                                continue;
                            };
                            builder.into_diagnostic(
                                "Type arguments for `Literal` must be `None`, \
                                a literal value (int, bool, str, or bytes), \
                                or an enum member",
                            );
                        }
                        return Ok(Type::unknown());
                    }
                },
                // basedpython: a range is a literal type that holds many values, and written as a
                // value it is the same kind of object `Literal[1]` is: a type form, which
                // `isinstance` does not take, and which `|` joins into a union
                SpecialFormType::LiteralRange => {
                    let ty = self.infer_range_type_expression(subscript);
                    return Ok(if ty.is_unknown() {
                        ty
                    } else {
                        Type::KnownInstance(KnownInstanceType::Literal(InternedType::new(db, ty)))
                    });
                }
                SpecialFormType::Annotated => {
                    return Ok(self
                        .parse_subscription_of_annotated_special_form(
                            subscript,
                            Self::infer_type_expression,
                        )
                        .map_or(Type::unknown(), |ty| {
                            Type::KnownInstance(KnownInstanceType::Annotated(InternedType::new(
                                db, ty,
                            )))
                        }));
                }
                SpecialFormType::Optional => {
                    if matches!(**slice, ast::Expr::Tuple(_))
                        && let Some(builder) =
                            self.context.report_lint(&INVALID_TYPE_FORM, subscript)
                    {
                        builder.into_diagnostic(format_args!(
                            "`typing.Optional` requires exactly one argument"
                        ));
                    }

                    let ty = self.infer_type_expression(slice);

                    // `Optional[None]` is equivalent to `None`:
                    if ty.is_none(db) {
                        return Ok(ty);
                    }
                    return Ok(Type::KnownInstance(KnownInstanceType::UnionType(
                        UnionTypeInstance::from_type_expression(
                            db,
                            UnionType::from_two_elements(db, env, ty, Type::none(db, env)),
                        ),
                    )));
                }
                SpecialFormType::Union => match **slice {
                    ast::Expr::Tuple(ref tuple) => {
                        let elements = tuple.iter().map(|elt| self.infer_type_expression(elt));

                        let union_type = Type::KnownInstance(KnownInstanceType::UnionType(
                            UnionTypeInstance::from_type_expression(
                                db,
                                UnionType::from_elements(db, env, elements),
                            ),
                        ));

                        if tuple.is_empty()
                            && let Some(builder) =
                                self.context.report_lint(&INVALID_TYPE_FORM, subscript)
                        {
                            builder.into_diagnostic(
                                "`typing.Union` requires at least one type argument",
                            );
                        }

                        return Ok(union_type);
                    }
                    _ => {
                        return Ok(self.infer_expression(slice, TypeContext::default()));
                    }
                },
                SpecialFormType::Type => {
                    // Similar to the branch above that handles `type[…]`, handle `typing.Type[…]`
                    let argument_ty = self.infer_type_expression(slice);
                    return Ok(Type::KnownInstance(KnownInstanceType::TypeGenericAlias(
                        InternedType::new(db, argument_ty),
                    )));
                }
                SpecialFormType::TypingCallable | SpecialFormType::CollectionsAbcCallable => {
                    let callable = self
                        .infer_callable_type(subscript)
                        .as_callable()
                        .expect("always returns Type::Callable");

                    return Ok(Type::KnownInstance(KnownInstanceType::Callable(callable)));
                }
                SpecialFormType::Unpack => {
                    self.store_type_expression_flags(
                        ast::ExprRef::from(subscript),
                        TypeExpressionFlags::UNPACK,
                    );

                    let previously_in_unpack_type_argument = self
                        .context
                        .inference_flags
                        .replace(InferenceFlags::IN_UNPACK_TYPE_ARGUMENT, true);
                    let inner_ty = self.infer_type_expression(slice);
                    self.context.inference_flags.set(
                        InferenceFlags::IN_UNPACK_TYPE_ARGUMENT,
                        previously_in_unpack_type_argument,
                    );

                    return Ok(
                        if inner_ty.is_typevartuple_or_instance(db)
                            || inner_ty.exact_tuple_instance_spec(db).is_some()
                        {
                            inner_ty
                        } else {
                            self.store_type_expression_flags(
                                ast::ExprRef::from(subscript),
                                TypeExpressionFlags::INVALID_UNPACK,
                            );
                            Type::unknown()
                        },
                    );
                }
                SpecialFormType::LegacyStdlibAlias(alias) => {
                    let AliasSpec {
                        class,
                        expected_argument_number,
                    } = alias.alias_spec();

                    let args = if let ast::Expr::Tuple(t) = &**slice {
                        &*t.elts
                    } else {
                        std::slice::from_ref(&**slice)
                    };

                    if args.len() != expected_argument_number
                        && let Some(builder) =
                            self.context.report_lint(&INVALID_TYPE_FORM, subscript)
                    {
                        let noun = if expected_argument_number == 1 {
                            "argument"
                        } else {
                            "arguments"
                        };
                        builder.into_diagnostic(format_args!(
                            "`typing.{name}` requires exactly \
                                {expected_argument_number} {noun}, got {got}",
                            name = special_form.name(),
                            got = args.len()
                        ));
                    }

                    let arg_types: Vec<_> = args
                        .iter()
                        .map(|arg| self.infer_type_expression(arg))
                        .collect();

                    return Ok(class
                        .to_specialized_class_type(db, env, arg_types)
                        .map(Type::from)
                        .unwrap_or_else(Type::unknown));
                }
                _ => {}
            },

            Type::KnownInstance(
                KnownInstanceType::UnionType(_)
                | KnownInstanceType::Annotated(_)
                | KnownInstanceType::Callable(_)
                | KnownInstanceType::TypeGenericAlias(_),
            ) => {
                return Ok(
                    self.infer_explicit_type_alias_specialization(subscript, value_ty, false)
                );
            }
            Type::Dynamic(DynamicType::Unknown) => {
                let slice_ty = self.infer_expression(slice, TypeContext::default());
                let mut variables = FxOrderSet::default();
                slice_ty.bind_and_find_all_legacy_typevars(
                    db,
                    env,
                    self.typevar_binding_context,
                    &mut variables,
                );
                return Ok(
                    GenericContext::try_from_typevar_instances(db, env, variables)
                        .map_or(Type::unknown(), |context| {
                            Type::Dynamic(DynamicType::UnknownGeneric(context))
                        }),
                );
            }
            _ => {}
        }

        let slice_ty = self.infer_expression(slice, TypeContext::default());
        self.infer_subscript_expression_types(subscript, value_ty, slice_ty, ExprContext::Load, tcx)
            .map(|ty| self.narrow_source_place(source_place.as_ref(), ty, &constraint_keys))
            .map_err(|recovery_ty| {
                self.narrow_source_place(source_place.as_ref(), recovery_ty, &constraint_keys)
            })
    }

    pub(super) fn infer_explicit_class_specialization(
        &mut self,
        subscript: &ast::ExprSubscript,
        value_ty: Type<'db>,
        generic_class: StaticClassLiteral<'db>,
        generic_context: GenericContext<'db>,
        make_type: impl Fn(ClassType<'db>) -> Type<'db>,
    ) -> Type<'db> {
        let env = self.program_environment();
        let db = self.db();
        let specialize = &|types: &[Option<Type<'db>>]| {
            make_type(generic_class.apply_specialization(db, |_| {
                generic_context.specialize_partial(db, types.iter().copied())
            }))
        };

        // Avoid constructing an identity specialization and a full protocol interface for the
        // many generic protocols that do not directly declare `__class__`.
        let disable_int_float_special_case = generic_class.is_protocol(db)
            && place_table(db, generic_class.body_scope(db))
                .symbol_id("__class__")
                .is_some()
            && generic_class
                .identity_specialization(db)
                .into_protocol_class(db)
                .is_some_and(|protocol| {
                    protocol
                        .interface(db)
                        .includes_generic_writable_instance_member(
                            db,
                            env,
                            "__class__",
                            generic_context,
                        )
                });
        let previously_disabled_int_float_special_case =
            disable_int_float_special_case.then(|| {
                self.context
                    .inference_flags
                    .replace(InferenceFlags::DISABLE_INT_FLOAT_SPECIAL_CASE, true)
            });

        // a reified class keeps its type arguments as runtime values, so they are read where
        // they are written even inside a specialization whose type arguments are deferred:
        // `list[Box[F]]` hands `Box` the object `F`, not a forward reference to it
        let result = if crate::types::subscript::defers_type_arguments(db, value_ty) {
            self.infer_explicit_callable_specialization(
                subscript,
                value_ty,
                Some(generic_context),
                specialize,
            )
        } else {
            self.infer_as_evaluated(|builder| {
                builder.infer_explicit_callable_specialization(
                    subscript,
                    value_ty,
                    Some(generic_context),
                    specialize,
                )
            })
        };

        if let Some(previously_disabled_int_float_special_case) =
            previously_disabled_int_float_special_case
        {
            self.context.inference_flags.set(
                InferenceFlags::DISABLE_INT_FLOAT_SPECIAL_CASE,
                previously_disabled_int_float_special_case,
            );
        }

        result
    }

    pub(super) fn infer_explicit_type_alias_type_specialization(
        &mut self,
        subscript: &ast::ExprSubscript,
        value_ty: Type<'db>,
        generic_type_alias: TypeAliasType<'db>,
        generic_context: GenericContext<'db>,
        make_type: impl Fn(TypeAliasType<'db>) -> Type<'db>,
    ) -> Type<'db> {
        let db = self.db();
        if generic_type_alias.specialization(db).is_some() {
            if !self.in_string_annotation() {
                self.infer_expression(&subscript.slice, TypeContext::default());
            }
            if let Some(builder) = self.context.report_lint(&NOT_SUBSCRIPTABLE, subscript) {
                let mut diagnostic =
                    builder.into_diagnostic("Cannot specialize non-generic type alias");
                diagnostic.set_primary_annotation_message("Double specialization is not allowed");
            }
            return Type::unknown();
        }

        // basedpython: the alias the arguments specialize, whatever type `make_type` builds of it
        let specialized_alias = Cell::new(None);
        let specialize = &|types: &[Option<Type<'db>>]| {
            let type_alias = generic_type_alias.apply_specialization(db, |_| {
                generic_context.specialize_partial(db, types.iter().copied())
            });
            specialized_alias.set(Some(type_alias));

            make_type(type_alias)
        };

        let specialized = self.infer_explicit_callable_specialization(
            subscript,
            value_ty,
            Some(generic_context),
            specialize,
        );

        // basedpython: a match type whose arguments are all known but match no `case` has no
        // value. Silently yielding `Unknown` would hide a mistake the author can act on —
        // either an argument is wrong or the match is missing a case
        if let Some(type_alias) = specialized_alias.get()
            && let Some(alias) = type_alias.as_pep_695_type_alias()
            && matches!(
                evaluate_match_type(db, alias),
                Some(MatchTypeOutcome::NoCaseMatched)
            )
            && let Some(builder) = self.context.report_lint(&INVALID_TYPE_ARGUMENTS, subscript)
        {
            builder.into_diagnostic(format_args!(
                "No `case` of match type `{}` matches these type arguments",
                type_alias.name(db),
            ));
        }

        specialized
    }

    fn infer_explicit_function_specialization(
        &mut self,
        subscript: &ast::ExprSubscript,
        value_ty: Type<'db>,
        generic_context: GenericContext<'db>,
    ) -> Type<'db> {
        let db = self.db();
        let env = self.program_environment();
        let specialize = &|types: &[Option<Type<'db>>]| {
            let specialization = generic_context.specialize_partial(db, types.iter().copied());
            let specialized = value_ty.apply_specialization(db, specialization);
            // the call gives what a `_` leaves out, so the signature is generic in it
            let holes = types
                .iter()
                .flatten()
                .filter_map(|ty| GenericContext::of_holes(db, env, *ty))
                .reduce(|holes, more| holes.merge(db, more));
            match (holes, specialized) {
                (Some(holes), Type::FunctionLiteral(function)) => {
                    Type::FunctionLiteral(function.with_inherited_generic_context(db, holes))
                }
                (Some(holes), Type::BoundMethod(method)) => match method.function(db) {
                    Some(function) => Type::BoundMethod(method.with_func(
                        db,
                        Type::FunctionLiteral(function.with_inherited_generic_context(db, holes)),
                    )),
                    None => specialized,
                },
                _ => specialized,
            }
        };

        self.infer_explicit_callable_specialization(
            subscript,
            value_ty,
            Some(generic_context),
            specialize,
        )
    }

    pub(super) fn infer_explicit_callable_specialization(
        &mut self,
        subscript: &ast::ExprSubscript,
        value_ty: Type<'db>,
        generic_context: Option<GenericContext<'db>>,
        specialize: &dyn Fn(&[Option<Type<'db>>]) -> Type<'db>,
    ) -> Type<'db> {
        let previously_allowed_paramspec = self
            .context
            .inference_flags
            .replace(InferenceFlags::ALLOW_PARAMSPEC_TYPE_EXPR, true);
        let result = self.infer_explicit_callable_specialization_impl(
            subscript,
            value_ty,
            generic_context,
            specialize,
        );
        self.context.inference_flags.set(
            InferenceFlags::ALLOW_PARAMSPEC_TYPE_EXPR,
            previously_allowed_paramspec,
        );
        result
    }

    /// basedpython: a subscript of a value, whose `_` arguments are left for a call of it to give
    fn infer_open_specialization(
        &mut self,
        subscript: &ast::ExprSubscript,
        infer: impl FnOnce(&mut Self) -> Type<'db>,
    ) -> Type<'db> {
        // a subscript that is itself inside a type expression leaves its `_` to what completes
        // that type
        if self
            .inference_flags()
            .contains(InferenceFlags::IN_TYPE_EXPRESSION)
        {
            return infer(self);
        }
        let holes = if self.type_holes == TypeHoles::Called(subscript.into()) {
            TypeHoles::Given
        } else {
            TypeHoles::Rejected
        };
        let outer_holes = std::mem::replace(&mut self.type_holes, holes);
        let result = infer(self);
        self.type_holes = outer_holes;
        result
    }

    /// basedpython: the argument given for `typevar`, where a `_` takes on the bounds of the type
    /// parameter it is left out of
    fn bounded_type_argument(
        &self,
        typevar: BoundTypeVarInstance<'db>,
        provided_type: Type<'db>,
        prefix: TypeArgumentPrefix<'_, 'db>,
    ) -> Type<'db> {
        let db = self.db();
        let Type::TypeVar(hole) = provided_type else {
            return provided_type;
        };
        if !hole.is_hole(db) {
            return provided_type;
        }
        let (bound_or_constraints, lower_bound) = self.type_argument_bounds(typevar, prefix);
        if bound_or_constraints.is_none() && lower_bound.is_none() {
            return provided_type;
        }
        Type::TypeVar(hole.with_hole_bounds(db, bound_or_constraints, lower_bound))
    }

    /// basedpython: puts `provided`, the argument for `typevar`, under every `_` among `given` that
    /// the bound of `typevar` names, as what the call gives one has to leave the bound met.
    ///
    /// `f[_, str]` of a `def f[A, B: A]` leaves an `A` out that takes a `str`
    fn hold_open_bound(
        &self,
        typevar: BoundTypeVarInstance<'db>,
        provided: Type<'db>,
        generic_context: Option<GenericContext<'db>>,
        given: &mut [Option<Type<'db>>],
    ) {
        let db = self.db();
        let env = self.program_environment();
        let prefix = TypeArgumentPrefix {
            generic_context,
            provided: given,
        };
        let (Some(TypeVarBoundOrConstraints::UpperBound(bound)), _) =
            self.type_argument_bounds(typevar, prefix)
        else {
            return;
        };
        let Some(floors) = GenericContext::of_holes(db, env, bound)
            .and_then(|holes| holes.fill_holes(db, env, bound, provided))
        else {
            return;
        };
        for argument in given {
            let Some(Type::TypeVar(hole)) = *argument else {
                continue;
            };
            if let Some(floor) = floors.get(db, hole) {
                let typevar = hole.typevar(db);
                let floor = typevar.lower_bound(db).map_or(floor, |lower_bound| {
                    UnionType::from_two_elements(db, env, lower_bound, floor)
                });
                *argument = Some(Type::TypeVar(hole.with_hole_bounds(
                    db,
                    typevar.bound_or_constraints(db, env),
                    Some(floor),
                )));
            }
        }
    }

    /// The bounds an argument for `typevar` has to meet, given the arguments before it.
    ///
    /// a bound may name a type parameter that precedes this one, and what it means here is the
    /// argument that filled that parameter, not the parameter itself
    fn type_argument_bounds(
        &self,
        typevar: BoundTypeVarInstance<'db>,
        prefix: TypeArgumentPrefix<'_, 'db>,
    ) -> (Option<TypeVarBoundOrConstraints<'db>>, Option<Type<'db>>) {
        let db = self.db();
        let env = self.program_environment();
        let lower_bound = prefix.substitute(db, env, typevar.typevar(db).lower_bound(db));
        let bound_or_constraints =
            typevar
                .typevar(db)
                .bound_or_constraints(db, env)
                .map(|bound_or_constraints| match bound_or_constraints {
                    TypeVarBoundOrConstraints::UpperBound(bound) => {
                        TypeVarBoundOrConstraints::UpperBound(
                            prefix.substitute(db, env, Some(bound)).unwrap_or(bound),
                        )
                    }
                    constraints @ TypeVarBoundOrConstraints::Constraints(_) => constraints,
                });
        (bound_or_constraints, lower_bound)
    }

    fn infer_explicit_callable_specialization_impl(
        &mut self,
        subscript: &ast::ExprSubscript,
        value_ty: Type<'db>,
        generic_context: Option<GenericContext<'db>>,
        specialize: &dyn Fn(&[Option<Type<'db>>]) -> Type<'db>,
    ) -> Type<'db> {
        /// A type argument after expanding any allowed `Unpack[tuple[...]]` syntax.
        #[derive(Clone, Copy)]
        struct TypeArgument<'ast, 'db> {
            /// The source expression used for diagnostics and deferred inference.
            node: &'ast ast::Expr,
            /// The already-inferred type, if this argument did not need deferred inference.
            ty: Option<Type<'db>>,
            /// Whether this argument still needs unpacking after fixed tuples have been expanded.
            is_unpack: bool,
            /// The index of the original source argument before any `Unpack` expansion.
            source_index: usize,
        }

        let env = self.program_environment();
        let db = self.db();
        let slice_node = subscript.slice.as_ref();

        let exactly_one_paramspec =
            generic_context.is_some_and(|context| context.exactly_one_paramspec(db));
        // python reads `A[int, str]` as `A[[int, str]]` for a class whose one type parameter is a
        // `ParamSpec`. basedpython writes the list as `A[(int, str)]`, and `A[int, str]` gives two
        // type arguments, as it does for every other generic
        let reads_bare_parameters = exactly_one_paramspec && !self.is_basedpython_file();
        // basedpython: a keyword-variadic pack (`class A[**Kwargs]`) is specialized by keyword,
        // and every keyword argument is one of its fields. its presence therefore changes what
        // a keyword argument means: with a pack, `A[foo=int]` names a *field*; without one,
        // `A[T=int]` names a *typevar*. the two spellings can't be mixed, so any other typevar
        // in a pack's context is specialized positionally
        let has_keyword_pack = generic_context.is_some_and(|context| {
            context
                .variables(db)
                .any(|typevar| typevar.is_keyword_variadic(db))
        });
        let (type_arguments, store_inferred_type_arguments) =
            type_argument_nodes(db, slice_node, generic_context, self.is_basedpython_file());
        if exactly_one_paramspec
            && !reads_bare_parameters
            && let ast::Expr::Tuple(tuple) = slice_node
            && type_arguments.len() > 1
            && !type_arguments
                .iter()
                .any(|e| matches!(e, ast::Expr::Named(n) if n.label().is_some()))
        {
            // specialize to the parameter list the arguments spell, so what reads the result is
            // checked against what was meant
            let parameters = self
                .infer_paramspec_explicit_specialization_value(slice_node, None, true)
                .unwrap_or_else(|()| Type::paramspec_value_callable(db, Parameters::unknown()));
            // parentheses make a list of types, which holds neither another list nor a `ParamSpec`
            let is_list_of_types = !type_arguments.iter().any(|argument| {
                argument.is_tuple_expr() || self.is_explicit_paramspec_argument(argument)
            });
            if let Some(builder) = self.context.report_lint(&INVALID_TYPE_ARGUMENTS, tuple) {
                let description = CallableDescription::new(db, value_ty);
                let mut diagnostic = builder.into_diagnostic(format_args!(
                    "Too many type arguments{}: expected 1, got {}",
                    description.map_or_default(|description| format!(" to {description}")),
                    type_arguments.len(),
                ));
                if is_list_of_types {
                    let source = source_text(db, self.file());
                    diagnostic.help(format_args!(
                        "Write a parameter list in parentheses: `({})`",
                        type_arguments
                            .iter()
                            .map(|argument| &source[argument.range()])
                            .format(", ")
                    ));
                }
            }
            self.store_expression_type(slice_node, parameters);
            return specialize(&[Some(parameters)]);
        }

        let typevars: Vec<_> =
            generic_context.map_or_default(|context| context.variables(db).collect());
        let typevars_len = typevars.len();
        let typevartuple_index = typevars
            .iter()
            .position(|typevar| typevar.is_typevartuple(db));

        // basedpython: kw-form type subscript like `A[R=str, T=int]`. bind
        // each kw arg to its named typevar; bare positional args fill the
        // remaining typevar slots in declaration order. unbound typevars
        // fall through to their declared default (or error if none).
        // `bp_kw_slots[i] = Some(expr)` if typevar i has a bound expr,
        // `None` if it should fall back to the declared default
        let has_keyword_argument = type_arguments
            .iter()
            .any(|e| matches!(e, ast::Expr::Named(n) if n.label().is_some()));
        let has_keyword_rest = type_arguments.iter().any(|argument| {
            matches!(
                ParameterField::of(argument),
                ParameterField::KeywordVariadic { .. }
            )
        });
        // a separated list also takes this path when every argument is positional, so that a
        // keyword-only type variable filled by position is still caught
        // a context to bind names against is what this path needs: without one there is no
        // type parameter a keyword could name, and the positional path reports the arguments
        let bp_kw_slots: Option<Vec<TypeArgumentSlot<'_>>> = if self.is_basedpython_file()
            && let Some(generic_context) = generic_context
            && (has_keyword_argument
                || has_keyword_rest
                || has_keyword_pack
                || generic_context.has_type_param_separators(db))
        {
            let parameters = TypeArgumentParameter::of_context(db, generic_context);
            let binding = bind_type_arguments(&parameters, type_arguments);
            // arguments that reached no slot would otherwise be dropped, silently specializing
            // the class to something the source never asked for
            let described = || {
                CallableDescription::new(db, value_ty)
                    .map(|description| format!(" for {description}"))
                    .unwrap_or_default()
            };
            for error in &binding.errors {
                match *error {
                    // basedpython: a `*Ts` variadic cannot be given by name, the same way `*args`
                    // rejects a keyword argument — it binds an unknown-length run of positions, so
                    // a single `Ts=int` is meaningless
                    TypeArgumentError::VariadicByName {
                        parameter,
                        argument,
                    } => {
                        if let Some(builder) =
                            self.context.report_lint(&INVALID_TYPE_ARGUMENTS, argument)
                        {
                            builder.into_diagnostic(format_args!(
                                "Type variable `{}` is variadic and cannot be given by name",
                                parameters[parameter].name,
                            ));
                        }
                    }
                    // basedpython: `/` and a bare `*` restrict how a type argument may be
                    // given, exactly as they do for a value parameter
                    TypeArgumentError::PositionalOnlyByName {
                        parameter,
                        argument,
                    } => {
                        if let Some(builder) =
                            self.context.report_lint(&INVALID_TYPE_ARGUMENTS, argument)
                        {
                            builder.into_diagnostic(format_args!(
                                "Type variable `{}` is positional-only",
                                parameters[parameter].name,
                            ));
                        }
                    }
                    TypeArgumentError::KeywordOnlyByPosition {
                        parameter,
                        argument,
                    } => {
                        if let Some(builder) =
                            self.context.report_lint(&INVALID_TYPE_ARGUMENTS, argument)
                        {
                            builder.into_diagnostic(format_args!(
                                "Type variable `{}` is keyword-only",
                                parameters[parameter].name,
                            ));
                        }
                    }
                    TypeArgumentError::RestWithoutPack(argument) => {
                        if let Some(builder) =
                            self.context.report_lint(&INVALID_TYPE_ARGUMENTS, argument)
                        {
                            builder.into_diagnostic(format_args!(
                                "`**=` gives fields to a keyword-variadic pack{}, which has none",
                                described(),
                            ));
                        }
                        self.infer_keyword_rest(argument);
                    }
                    TypeArgumentError::Unmatched(argument) => {
                        if let Some(builder) =
                            self.context.report_lint(&INVALID_TYPE_ARGUMENTS, argument)
                        {
                            builder.into_diagnostic(format_args!(
                                "Too many type arguments{}: expected {typevars_len}",
                                described(),
                            ));
                        }
                        self.infer_type_expression(argument);
                    }
                    // the parser reports a keyword given twice
                    TypeArgumentError::DuplicateName { .. } => {}
                    TypeArgumentError::UnknownName { name, .. } => {
                        if let Some(builder) =
                            self.context.report_lint(&INVALID_TYPE_ARGUMENTS, subscript)
                        {
                            builder.into_diagnostic(format_args!(
                                "No type variable named `{name}`{}",
                                described(),
                            ));
                        }
                    }
                }
            }
            Some(binding.slots)
        } else {
            None
        };
        // basedpython kw-form: bypass the source-order pipeline and bind by
        // typevar name directly. unbound typevars use their declared default
        if let Some(slots) = bp_kw_slots {
            // the transpiler writes a keyword subscript positionally, each type parameter left
            // out as the default it takes
            if has_keyword_argument {
                let defaults: Vec<String> = typevars
                    .iter()
                    .zip(slots.iter())
                    .filter(|(_, slot)| matches!(slot, TypeArgumentSlot::Default))
                    .filter_map(|(typevar, _)| typevar.default_type(db))
                    .map(|default| {
                        default
                            .display_with(
                                db,
                                env,
                                DisplaySettings::default().with_reduced_symbolic_operations(),
                            )
                            .to_string()
                    })
                    .collect();
                if !defaults.is_empty() {
                    self.context.record_written_type(WrittenType {
                        range: subscript.range(),
                        written: Written::Defaults(format!("({},)", defaults.join(", ")).into()),
                    });
                }
            }
            let mut specialization_types: Vec<Option<Type<'db>>> = Vec::with_capacity(typevars_len);
            let mut missing_typevars: Vec<_> = Vec::new();
            for (typevar, slot) in typevars.iter().zip(slots.iter()) {
                match slot {
                    TypeArgumentSlot::Given(expr) if typevar.is_paramspec(db) => {
                        let parameters = self
                            .infer_paramspec_explicit_specialization_value(expr, None, false)
                            .unwrap_or_else(|()| {
                                Type::paramspec_value_callable(db, Parameters::unknown())
                            });
                        specialization_types.push(Some(parameters));
                    }
                    TypeArgumentSlot::Given(expr) => {
                        let provided_type = self.infer_type_expression(expr);
                        let provided_type = self.bounded_type_argument(
                            *typevar,
                            provided_type,
                            TypeArgumentPrefix {
                                generic_context,
                                provided: &specialization_types,
                            },
                        );
                        if self
                            .check_type_argument_bounds(
                                *typevar,
                                provided_type,
                                *expr,
                                TypeArgumentPrefix {
                                    generic_context,
                                    provided: &specialization_types,
                                },
                            )
                            .is_some()
                        {
                            specialization_types.push(Some(Type::unknown()));
                        } else {
                            self.hold_open_bound(
                                *typevar,
                                provided_type,
                                generic_context,
                                &mut specialization_types,
                            );
                            specialization_types.push(Some(provided_type));
                        }
                    }
                    TypeArgumentSlot::Pack { fields, rest } => {
                        let mut parameters: Vec<_> = fields
                            .iter()
                            .map(|(name, expr)| {
                                let field_type = self.infer_type_expression(expr);
                                Parameter::keyword_only((*name).clone())
                                    .with_annotated_type(field_type)
                            })
                            .collect();
                        parameters.extend(rest.and_then(|rest| self.infer_keyword_rest(rest)));
                        let parameters = Parameters::standard(parameters);
                        let provided_type = Type::paramspec_value_callable(db, parameters);
                        self.check_pack_bound(*typevar, provided_type, subscript);
                        specialization_types.push(Some(provided_type));
                    }
                    TypeArgumentSlot::Run(exprs) => {
                        let mut tuple_builder = TupleSpecBuilder::with_capacity(exprs.len());
                        for expr in exprs.iter().copied() {
                            let previously_in_valid_unpack_context = self
                                .context
                                .inference_flags
                                .replace(InferenceFlags::IN_VALID_UNPACK_CONTEXT, true);
                            let provided_type = self.infer_type_expression(expr);
                            self.context.inference_flags.set(
                                InferenceFlags::IN_VALID_UNPACK_CONTEXT,
                                previously_in_valid_unpack_context,
                            );
                            // `*tuple[int, str]` contributes its elements, not itself
                            if self
                                .type_expression_flags(expr)
                                .contains(TypeExpressionFlags::UNPACK)
                                && let Some(tuple) = provided_type.exact_tuple_instance_spec(db)
                            {
                                tuple_builder =
                                    tuple_builder.concat(db, env, self.gradual_reading(), &tuple);
                            } else {
                                tuple_builder.push(provided_type);
                            }
                        }
                        let provided_type =
                            Type::tuple(TupleType::new(db, env.program(db), tuple_builder.build()));
                        self.check_pack_bound(*typevar, provided_type, subscript);
                        specialization_types.push(Some(provided_type));
                    }
                    TypeArgumentSlot::NamedVariadic(expr) => {
                        // still type-check the expression so its own diagnostics fire, then fill
                        // the slot gradually — the variadic error was already reported
                        let _ = self.infer_type_expression(expr);
                        specialization_types.push(Some(Type::unknown()));
                    }
                    TypeArgumentSlot::Default => {
                        if typevar.default_type(db).is_some() {
                            specialization_types.push(None);
                        } else {
                            missing_typevars.push(*typevar);
                        }
                    }
                }
            }
            if !missing_typevars.is_empty() {
                if let Some(builder) = self.context.report_lint(&INVALID_TYPE_ARGUMENTS, subscript)
                {
                    let description = CallableDescription::new(db, value_ty);
                    let s = if missing_typevars.len() > 1 { "s" } else { "" };
                    builder.into_diagnostic(format_args!(
                        "No type argument{s} provided for required type variable{s} `{}`{}",
                        missing_typevars
                            .iter()
                            .map(|tv| tv.typevar(db).name(db))
                            .format("`, `"),
                        description
                            .map(|description| format!(" of {description}"))
                            .unwrap_or_default()
                    ));
                }
                let unknowns = typevars
                    .iter()
                    .map(|tv| {
                        Some(if tv.is_paramspec(db) {
                            Type::paramspec_value_callable(db, Parameters::unknown())
                        } else {
                            Type::unknown()
                        })
                    })
                    .collect::<Vec<_>>();
                return specialize(&unknowns);
            }
            return specialize(&specialization_types);
        }

        let mut inferred_type_arguments = vec![None; type_arguments.len()];

        let pack_before_paramspec = typevartuple_index
            .filter(|&index| typevars[index + 1..].iter().any(|var| var.is_paramspec(db)));

        // G[int, [str], Any] binds int to the pack, then [str] and Any to successive ParamSpecs.
        let suffix_len = |pack_index: usize, arguments: &[TypeArgument]| {
            let available = arguments.len().saturating_sub(pack_index);
            if !typevars
                .last()
                .is_some_and(|last| last.is_paramspec(db) && last.default_type(db).is_some())
            {
                return (typevars_len - pack_index - 1).min(available);
            }

            let paramspec_count = typevars
                .iter()
                .rev()
                .take_while(|var| var.is_paramspec(db))
                .count();
            let paramspec_start = typevars_len - paramspec_count;
            let fixed_suffix = paramspec_start - pack_index - 1;
            let paramspec_slots = available.saturating_sub(fixed_suffix).min(paramspec_count);
            let suffix = &arguments[arguments.len() - paramspec_slots..];
            let explicit = suffix
                .iter()
                .position(|arg| arg.ty.is_none())
                .map_or(0, |index| suffix.len() - index);
            let required = typevars[paramspec_start..]
                .iter()
                .take_while(|var| var.default_type(db).is_none())
                .count();
            (fixed_suffix + required.max(explicit)).min(available)
        };
        // basedpython: a parenthesized tuple is a parameter list where a `ParamSpec` takes it, and
        // a tuple type where the pack does
        let basedpython = self.is_basedpython_file();
        let mut expanded_type_arguments = Vec::with_capacity(type_arguments.len());

        for (source_index, expr) in type_arguments.iter().enumerate() {
            let index = expanded_type_arguments.len();
            // A later unpack can shift a parameter list into or out of a ParamSpec slot.
            // Infer it only after we know how many arguments each unpack contributes.
            let fixed_paramspec = typevars.get(index).is_some_and(|var| var.is_paramspec(db));
            let defer = if pack_before_paramspec.is_some_and(|pack| index >= pack) {
                (basedpython && matches!(expr, ast::Expr::Tuple(tuple) if tuple.parenthesized))
                    || self.is_explicit_paramspec_argument(expr)
            } else if fixed_paramspec && typevartuple_index.is_some() {
                // Even a leading ParamSpec can shift when its apparent argument is an unpack.
                match expr {
                    ast::Expr::Starred(_) | ast::Expr::StringLiteral(_) => false,
                    ast::Expr::Subscript(subscript) if is_dotted_name(&subscript.value) => {
                        self.speculate()
                            .infer_type_expression_reference(&subscript.value)
                            .0
                            != Type::SpecialForm(SpecialFormType::Unpack)
                    }
                    _ => true,
                }
            } else {
                reads_bare_parameters || fixed_paramspec
            };
            if defer {
                expanded_type_arguments.push(TypeArgument {
                    node: expr,
                    ty: None,
                    is_unpack: false,
                    source_index,
                });
                continue;
            }

            let provided_type = if typevars_len == 0 {
                // If there are no typevars at all, this is not a generic type,
                // so we should not infer excess arguments as type expressions.
                // For example, `list[int][0]` — the `0` is not a type expression.
                self.infer_expression(expr, TypeContext::default())
            } else {
                let previously_in_valid_unpack_context = self
                    .context
                    .inference_flags
                    .replace(InferenceFlags::IN_VALID_UNPACK_CONTEXT, true);
                let provided_type = self.infer_type_expression(expr);
                self.context.inference_flags.set(
                    InferenceFlags::IN_VALID_UNPACK_CONTEXT,
                    previously_in_valid_unpack_context,
                );
                provided_type
            };

            inferred_type_arguments[source_index] = Some(provided_type);

            let type_expression_flags = self.type_expression_flags(expr);
            let is_unpack = type_expression_flags.contains(TypeExpressionFlags::UNPACK);

            if is_unpack
                && let Some(tuple) = provided_type.exact_tuple_instance_spec(db)
                && let Tuple::Fixed(tuple) = tuple.as_ref()
                && (typevartuple_index.is_some()
                    || (index <= typevars_len
                        && (index..index + tuple.len())
                            .all(|i| !typevars.get(i).is_some_and(|var| var.is_paramspec(db)))))
            {
                // Expand `Foo[Unpack[tuple[int, str]]]` to `Foo[int, str]`.
                expanded_type_arguments.extend(tuple.iter_all_elements().map(|ty| TypeArgument {
                    node: expr,
                    ty: Some(ty),
                    is_unpack: false,
                    source_index,
                }));
            } else {
                if is_unpack
                    && !self
                        .inference_flags()
                        .contains(InferenceFlags::IN_KWARG_ANNOTATION)
                    && typevartuple_index.is_none()
                    && !type_expression_flags.contains(TypeExpressionFlags::INVALID_UNPACK)
                    && let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, expr)
                {
                    if matches!(ParameterField::of(expr), ParameterField::Variadic { .. }) {
                        builder.into_diagnostic(
                            "`*=` gives any number of type arguments, which only a type parameter \
                             like `*Ts` takes",
                        );
                    } else {
                        builder.into_diagnostic(
                            "`Unpack` can only be used with a fixed tuple type in this context",
                        );
                    }
                }

                expanded_type_arguments.push(TypeArgument {
                    node: expr,
                    ty: Some(provided_type),
                    is_unpack,
                    source_index,
                });
            }
        }

        let expanded_type_arguments = if let Some(typevartuple_index) = typevartuple_index {
            let suffix_len = suffix_len(typevartuple_index, &expanded_type_arguments);
            let typevartuple_end = expanded_type_arguments
                .len()
                .saturating_sub(suffix_len)
                .max(typevartuple_index);
            let mut packed = Vec::with_capacity(typevars_len);

            let mut tuple_builder = TupleSpecBuilder::with_capacity(
                typevartuple_end.saturating_sub(typevartuple_index),
            );
            for type_argument in
                &expanded_type_arguments[..expanded_type_arguments.len().min(typevartuple_index)]
            {
                let provided_type = type_argument.ty.unwrap_or_else(Type::unknown);
                if type_argument.is_unpack
                    && let Some(tuple) = provided_type.exact_tuple_instance_spec(db)
                    && let Tuple::Variable(variable) = tuple.as_ref()
                    && variable.prefix_elements().is_empty()
                    && variable.suffix_elements().is_empty()
                    && let Some(variable_type) = variable.variable().homogeneous_type()
                {
                    tuple_builder = tuple_builder.concat(db, env, self.gradual_reading(), &tuple);
                    packed.push(TypeArgument {
                        ty: Some(variable_type),
                        ..*type_argument
                    });
                } else if type_argument.is_unpack
                    && (matches!(
                        provided_type,
                        Type::TypeVar(typevar) if typevar.is_typevartuple(db)
                    ) || matches!(
                        provided_type.exact_tuple_instance_spec(db).as_deref(),
                        Some(Tuple::Variable(variable))
                            if variable.variable().typevartuples(db).next().is_some()
                    ))
                {
                    if let Some(builder) = self
                        .context
                        .report_lint(&INVALID_TYPE_FORM, type_argument.node)
                    {
                        builder.into_diagnostic(
                            "A TypeVarTuple cannot be split to provide a fixed type argument",
                        );
                    }
                    packed.push(TypeArgument {
                        ty: Some(Type::unknown()),
                        ..*type_argument
                    });
                } else {
                    packed.push(*type_argument);
                }
            }

            let typevartuple_start = expanded_type_arguments.len().min(typevartuple_index);
            for type_argument in &expanded_type_arguments
                [typevartuple_start..expanded_type_arguments.len().min(typevartuple_end)]
            {
                let provided_type = type_argument.ty.unwrap_or_else(|| {
                    let previously_in_valid_unpack_context = self
                        .context
                        .inference_flags
                        .replace(InferenceFlags::IN_VALID_UNPACK_CONTEXT, true);
                    let provided_type = self.infer_type_expression(type_argument.node);
                    self.context.inference_flags.set(
                        InferenceFlags::IN_VALID_UNPACK_CONTEXT,
                        previously_in_valid_unpack_context,
                    );
                    inferred_type_arguments[type_argument.source_index] = Some(provided_type);
                    provided_type
                });
                if type_argument.is_unpack
                    && let Some(tuple) = provided_type.exact_tuple_instance_spec(db)
                {
                    tuple_builder = tuple_builder.concat(db, env, self.gradual_reading(), &tuple);
                } else if type_argument.is_unpack
                    && let Type::TypeVar(typevar) = provided_type
                    && typevar.is_typevartuple(db)
                {
                    tuple_builder = tuple_builder.concat_variadic_typevar(
                        db,
                        env,
                        self.gradual_reading(),
                        typevar,
                    );
                } else if let Type::TypeVar(typevar) = provided_type
                    && typevar.is_paramspec(db)
                {
                    if let Some(builder) = self
                        .context
                        .report_lint(&INVALID_TYPE_ARGUMENTS, type_argument.node)
                    {
                        builder.into_diagnostic(format_args!(
                            "`{}` cannot be used as a TypeVarTuple element",
                            provided_type.display(db, env)
                        ));
                    }
                    tuple_builder.push(Type::unknown());
                } else {
                    tuple_builder.push(provided_type);
                }
            }

            let mut packed_suffix = Vec::with_capacity(suffix_len);
            for type_argument in
                &expanded_type_arguments[expanded_type_arguments.len() - suffix_len..]
            {
                let provided_type = type_argument.ty.unwrap_or_else(Type::unknown);
                if type_argument.is_unpack
                    && let Some(tuple) = provided_type.exact_tuple_instance_spec(db)
                    && let Tuple::Variable(variable) = tuple.as_ref()
                    && variable.prefix_elements().is_empty()
                    && variable.suffix_elements().is_empty()
                    && let Some(variable_type) = variable.variable().homogeneous_type()
                {
                    tuple_builder = tuple_builder.concat(db, env, self.gradual_reading(), &tuple);
                    packed_suffix.push(TypeArgument {
                        ty: Some(variable_type),
                        ..*type_argument
                    });
                } else if type_argument.is_unpack
                    && (matches!(
                        provided_type,
                        Type::TypeVar(typevar) if typevar.is_typevartuple(db)
                    ) || matches!(
                        provided_type.exact_tuple_instance_spec(db).as_deref(),
                        Some(Tuple::Variable(variable))
                            if variable.variable().typevartuples(db).next().is_some()
                    ))
                {
                    if let Some(builder) = self
                        .context
                        .report_lint(&INVALID_TYPE_FORM, type_argument.node)
                    {
                        builder.into_diagnostic(
                            "A TypeVarTuple cannot be split to provide a fixed type argument",
                        );
                    }
                    packed_suffix.push(TypeArgument {
                        ty: Some(Type::unknown()),
                        ..*type_argument
                    });
                } else {
                    packed_suffix.push(*type_argument);
                }
            }

            if expanded_type_arguments.len() >= typevartuple_index {
                packed.push(TypeArgument {
                    node: expanded_type_arguments
                        .get(typevartuple_index)
                        .map_or(slice_node, |argument| argument.node),
                    ty: Some(Type::tuple(TupleType::new(
                        db,
                        env.program(db),
                        tuple_builder.build(),
                    ))),
                    is_unpack: false,
                    source_index: expanded_type_arguments
                        .get(typevartuple_index)
                        .map_or(0, |argument| argument.source_index),
                });
            }
            packed.extend(packed_suffix);

            packed
        } else {
            expanded_type_arguments
        };

        let mut specialization_types = Vec::with_capacity(typevars_len);
        let mut typevar_with_defaults = 0;
        let mut missing_typevars = vec![];
        let mut first_excess_type_argument_index = None;

        let mut error: Option<ExplicitSpecializationError> = None;

        for (index, item) in typevars
            .iter()
            .copied()
            .zip_longest(expanded_type_arguments.iter())
            .enumerate()
        {
            match item {
                EitherOrBoth::Both(typevar, type_argument) => {
                    if typevar.default_type(db).is_some() {
                        typevar_with_defaults += 1;
                    }

                    let provided_type = if typevar.is_paramspec(db) {
                        let provided_type = self
                            .infer_paramspec_explicit_specialization_value(
                                type_argument.node,
                                type_argument.ty,
                                reads_bare_parameters,
                            )
                            .unwrap_or_else(|()| {
                                error = Some(ExplicitSpecializationError::InvalidParamSpec);
                                Type::paramspec_value_callable(db, Parameters::unknown())
                            });
                        if type_argument.ty.is_none() {
                            inferred_type_arguments[type_argument.source_index] =
                                Some(provided_type);
                        }
                        provided_type
                    } else {
                        type_argument.ty.unwrap_or_else(|| {
                            let previously_in_valid_unpack_context = self
                                .context
                                .inference_flags
                                .replace(InferenceFlags::IN_VALID_UNPACK_CONTEXT, true);
                            let provided_type = self.infer_type_expression(type_argument.node);
                            self.context.inference_flags.set(
                                InferenceFlags::IN_VALID_UNPACK_CONTEXT,
                                previously_in_valid_unpack_context,
                            );
                            inferred_type_arguments[type_argument.source_index] =
                                Some(provided_type);
                            provided_type
                        })
                    };

                    // A ParamSpec cannot be used to specialize a regular TypeVar.
                    if !typevar.is_paramspec(db)
                        && let Type::TypeVar(tv) = provided_type
                        && tv.is_paramspec(db)
                    {
                        if let Some(builder) = self
                            .context
                            .report_lint(&INVALID_TYPE_ARGUMENTS, type_argument.node)
                        {
                            let mut diagnostic = builder.into_diagnostic(format_args!(
                                "ParamSpec `{}` cannot be used to specialize \
                                    type variable `{}`",
                                tv.typevar(db).name(db),
                                typevar.name(db),
                            ));
                            for (kind, var) in [("ParamSpec", tv), ("Type variable", typevar)] {
                                let Some(definition) = var.typevar(db).definition(db) else {
                                    continue;
                                };
                                let file = definition.file(db);
                                let module = parsed_module(db, definition.python_file(db)).load(db);
                                let range = definition.focus_range(db, &module).range();
                                diagnostic.annotate(
                                    Annotation::secondary(Span::from(file).with_range(range))
                                        .message(format_args!(
                                            "{kind} `{}` defined here",
                                            var.name(db)
                                        )),
                                );
                            }
                        }
                        error = Some(ExplicitSpecializationError::ParamSpecForTypeVar);
                        specialization_types.push(Some(Type::unknown()));
                        continue;
                    }

                    // basedpython: a pack's bound reads element-wise or whole-pack depending on
                    // its star count, and neither is the ordinary check below — that one would
                    // compare the packed tuple against an element bound and always fail
                    if typevar.is_typevartuple(db) && typevar.typevar(db).has_pack_bound(db, env) {
                        if self.check_pack_bound(typevar, provided_type, type_argument.node) {
                            error = Some(ExplicitSpecializationError::UnsatisfiedBound);
                        }
                        // the pack is kept even when it violates the bound: replacing it with
                        // `Unknown` would stop it reading as a tuple at all, and a match type
                        // over it would then report a second, misleading error
                        specialization_types.push(Some(provided_type));
                        continue;
                    }

                    let provided_type = self.bounded_type_argument(
                        typevar,
                        provided_type,
                        TypeArgumentPrefix {
                            generic_context,
                            provided: &specialization_types,
                        },
                    );
                    if let Some(failure) = self.check_type_argument_bounds(
                        typevar,
                        provided_type,
                        type_argument.node,
                        TypeArgumentPrefix {
                            generic_context,
                            provided: &specialization_types,
                        },
                    ) {
                        error = Some(failure);
                        specialization_types.push(Some(Type::unknown()));
                    } else {
                        self.hold_open_bound(
                            typevar,
                            provided_type,
                            generic_context,
                            &mut specialization_types,
                        );
                        specialization_types.push(Some(provided_type));
                    }
                }
                EitherOrBoth::Left(typevar) => {
                    if typevar.default_type(db).is_none() {
                        // This is an error case, so no need to push into the specialization types.
                        missing_typevars.push(typevar);
                    } else {
                        typevar_with_defaults += 1;
                        specialization_types.push(None);
                    }
                }
                EitherOrBoth::Right(_) => {
                    first_excess_type_argument_index.get_or_insert(index);
                }
            }
        }

        if !missing_typevars.is_empty() {
            if let Some(builder) = self.context.report_lint(&INVALID_TYPE_ARGUMENTS, subscript) {
                let description = CallableDescription::new(db, value_ty);
                let s = if missing_typevars.len() > 1 { "s" } else { "" };
                builder.into_diagnostic(format_args!(
                    "No type argument{s} provided for required type variable{s} `{}`{}",
                    missing_typevars
                        .iter()
                        .map(|tv| tv.typevar(db).name(db))
                        .format("`, `"),
                    description.map_or_default(|description| format!(" of {description}"))
                ));
            }
            error = Some(ExplicitSpecializationError::MissingTypeVars);
        }

        if let Some(first_excess_type_argument_index) = first_excess_type_argument_index {
            if typevars_len == 0 {
                // Type parameter list cannot be empty, so if we reach here, `value_ty` is not a generic type.
                if let Some(builder) = self.context.report_lint(&NOT_SUBSCRIPTABLE, subscript) {
                    let mut diagnostic = builder.into_diagnostic(format_args!(
                        "Cannot subscript non-generic type `{}`",
                        value_ty.display(db, env)
                    ));
                    let already_specialized = match value_ty {
                        Type::GenericAlias(_) => true,
                        Type::KnownInstance(KnownInstanceType::UnionType(union)) => union
                            .value_expression_types(db, env)
                            .any(|ty| ty.is_generic_alias()),
                        _ => value_ty.is_specialized_generic(db),
                    };
                    if already_specialized {
                        diagnostic.annotate(
                            self.context
                                .secondary(&*subscript.value)
                                .message("Type is already specialized"),
                        );
                    }
                }
                error = Some(ExplicitSpecializationError::NonGeneric);
            } else {
                let node = expanded_type_arguments[first_excess_type_argument_index].node;
                if let Some(builder) = self.context.report_lint(&INVALID_TYPE_ARGUMENTS, node) {
                    let description = CallableDescription::new(db, value_ty);
                    builder.into_diagnostic(format_args!(
                        "Too many type arguments{}: expected {}, got {}",
                        description.map_or_default(|description| format!(" to {description}")),
                        if typevar_with_defaults == 0 {
                            format!("{typevars_len}")
                        } else {
                            format!(
                                "between {} and {}",
                                typevars_len - typevar_with_defaults,
                                typevars_len
                            )
                        },
                        expanded_type_arguments.len(),
                    ));
                }
                error = Some(ExplicitSpecializationError::TooManyArguments);
            }
        }

        if store_inferred_type_arguments {
            self.store_expression_type(
                slice_node,
                Type::heterogeneous_tuple(
                    db,
                    env,
                    inferred_type_arguments
                        .into_iter()
                        .map(|ty| ty.unwrap_or(Type::unknown())),
                ),
            );
        }

        match error {
            Some(ExplicitSpecializationError::NonGeneric) => Type::unknown(),
            Some(
                ExplicitSpecializationError::MissingTypeVars
                | ExplicitSpecializationError::TooManyArguments,
            ) => {
                let unknowns = typevars
                    .iter()
                    .map(|typevar| {
                        Some(if typevar.is_paramspec(db) {
                            Type::paramspec_value_callable(db, Parameters::unknown())
                        } else if typevar.is_typevartuple(db) {
                            Type::homogeneous_tuple(db, env, Type::unknown())
                        } else {
                            Type::unknown()
                        })
                    })
                    .collect::<Vec<_>>();
                specialize(&unknowns)
            }
            Some(
                ExplicitSpecializationError::UnsatisfiedBound
                | ExplicitSpecializationError::UnsatisfiedConstraints
                | ExplicitSpecializationError::InvalidParamSpec
                | ExplicitSpecializationError::ParamSpecForTypeVar,
            )
            | None => specialize(&specialization_types),
        }
    }

    fn is_explicit_paramspec_argument(&self, expr: &ast::Expr) -> bool {
        let target = match expr {
            ast::Expr::List(_) | ast::Expr::EllipsisLiteral(_) => return true,
            ast::Expr::Subscript(subscript) => &subscript.value,
            _ => expr,
        };
        if !is_dotted_name(target) {
            return false;
        }
        // The argument will be inferred in its own context once we know which parameter it fills.
        let ty = self
            .speculate_without_diagnostics()
            .infer_expression(target, TypeContext::default());
        if expr.is_subscript_expr() {
            return ty == Type::SpecialForm(SpecialFormType::Concatenate);
        }
        match ty {
            Type::KnownInstance(KnownInstanceType::TypeVar(typevar)) => {
                typevar.is_paramspec(self.db())
            }
            Type::TypeVar(typevar) => {
                typevar.is_paramspec(self.db()) && typevar.paramspec_attr(self.db()).is_none()
            }
            _ => false,
        }
    }

    /// Infer the type of the expression that represents an explicit specialization of a
    /// `ParamSpec` type variable.
    ///
    /// `reads_bare_parameters` is whether `expr` can write a parameter list without brackets, as
    /// Python's `A[int, str]` does where the `ParamSpec` is the only type variable.
    pub(super) fn infer_paramspec_explicit_specialization_value(
        &mut self,
        expr: &ast::Expr,
        inferred_type: Option<Type<'db>>,
        reads_bare_parameters: bool,
    ) -> Result<Type<'db>, ()> {
        let env = self.program_environment();
        let db = self.db();

        match expr {
            ast::Expr::EllipsisLiteral(ellipsis) => {
                self.check_whole_parameter_list(ellipsis);
                return Ok(Type::paramspec_value_callable(
                    db,
                    self.ellipsis_parameters(),
                ));
            }

            // basedpython: a parenthesized tuple writes a parameter list for any `ParamSpec`
            ast::Expr::Tuple(tuple)
                if !(reads_bare_parameters
                    || self.is_basedpython_file() && tuple.parenthesized) =>
            {
                // Tuple expression is only allowed when the generic context contains only one
                // `ParamSpec` type variable and no other type variables. basedpython writes a
                // parameter list as a parenthesized tuple wherever one goes
            }

            ast::Expr::Tuple(ast::ExprTuple { elts, .. })
            | ast::Expr::List(ast::ExprList { elts, .. }) => {
                let previously_allowed_paramspec = self
                    .context
                    .inference_flags
                    .replace(InferenceFlags::ALLOW_PARAMSPEC_TYPE_EXPR, false);
                // basedpython: the slice is a parameters spec, so a `name: T` field keeps its
                // name and the `/` and `*` markers keep their meaning — the same shape the
                // callable arrow `(int, /, name: T)` builds
                let (slash, star) = match expr {
                    ast::Expr::Tuple(tuple) => (
                        tuple.parameter_slash().map(|i| i as usize),
                        tuple.parameter_star().map(|i| i as usize),
                    ),
                    _ => (None, None),
                };
                // and each element keeps the modifiers it was written with
                let params =
                    self.infer_parameter_spec_elements(elts, slash, star, |index| match expr {
                        ast::Expr::Tuple(tuple) => tuple.parameter_modifiers(index),
                        _ => CallableParameterModifiers::NONE,
                    });
                self.context.inference_flags.set(
                    InferenceFlags::ALLOW_PARAMSPEC_TYPE_EXPR,
                    previously_allowed_paramspec,
                );

                // We currently infer `Todo` for the parameters to avoid invalid diagnostics when
                // trying to check for assignability or any other relation. For example,
                // `*tuple[int, str]`, `Unpack[]`, etc. are not yet supported.
                let return_todo = std::iter::zip(elts, &params).any(|(element, param)| {
                    param.annotated_type().is_todo()
                        && matches!(element, ast::Expr::Starred(_) | ast::Expr::Subscript(_))
                });

                let parameters = if return_todo {
                    // TODO: `Unpack`
                    Parameters::todo()
                } else {
                    self.written_parameters(elts, params)
                };

                return Ok(Type::paramspec_value_callable(db, parameters));
            }

            ast::Expr::Subscript(subscript) if inferred_type.is_none() => {
                let value_ty = self.infer_expression(&subscript.value, TypeContext::default());

                if matches!(value_ty, Type::SpecialForm(SpecialFormType::Concatenate)) {
                    return Ok(Type::paramspec_value_callable(
                        db,
                        self.infer_concatenate_special_form(subscript),
                    ));
                }

                // Non-Concatenate subscript: fall back to todo. basedpython has no other subscript
                // that is a parameter list
                if !self.is_basedpython_file() {
                    return Ok(Type::paramspec_value_callable(db, Parameters::todo()));
                }
            }

            ast::Expr::Name(name) if name.is_invalid() => return Err(()),
            _ if matches!(expr, ast::Expr::Name(_) | ast::Expr::Attribute(_))
                || is_top_star_marker(expr)
                || inferred_type.is_some()
                    && (expr.is_subscript_expr()
                        || self
                            .type_expression_flags(expr)
                            .contains(TypeExpressionFlags::UNPACK)) =>
            {
                let previous_concatenate_context = self
                    .context
                    .inference_flags
                    .replace(InferenceFlags::IN_VALID_CONCATENATE_CONTEXT, true);
                let param_type = inferred_type.map_or_else(
                    || self.infer_type_expression(expr),
                    |ty| ty.resolve_type_alias(db),
                );
                // basedpython: an alias of `dynamic` is any parameter list, as `dynamic` is
                let param_type = if self.is_basedpython_file() {
                    param_type.resolve_type_alias(db)
                } else {
                    param_type
                };
                self.context.inference_flags.set(
                    InferenceFlags::IN_VALID_CONCATENATE_CONTEXT,
                    previous_concatenate_context,
                );

                // `type D = dynamic` leaves the parameters unchecked as `dynamic` does
                let param_type = match param_type.resolve_type_alias(db) {
                    any @ Type::Dynamic(DynamicType::Any) => any,
                    _ => param_type,
                };
                match param_type {
                    Type::TypeVar(typevar) if typevar.is_paramspec(db) => {
                        if typevar.paramspec_attr(db).is_none() {
                            return Ok(param_type);
                        }
                    }

                    Type::TypeVar(typevar) if typevar.is_hole(db) => {
                        if let Some(builder) = self.context.report_lint(&INVALID_TYPE_FORM, expr) {
                            builder.into_diagnostic(
                                "`_` leaves out one type argument, not a parameter list",
                            );
                        }
                        return Ok(Type::paramspec_value_callable(db, Parameters::unknown()));
                    }

                    Type::KnownInstance(KnownInstanceType::TypeVar(typevar))
                        if typevar.is_paramspec(db) =>
                    {
                        if let Some(diagnostic_builder) =
                            self.context.report_lint(&INVALID_TYPE_ARGUMENTS, expr)
                        {
                            diagnostic_builder.into_diagnostic(format_args!(
                                "ParamSpec `{}` is unbound",
                                typevar.name(db)
                            ));
                        }
                        return Err(());
                    }

                    // This is to handle the following case:
                    //
                    // ```python
                    // from typing import ParamSpec
                    //
                    // class Foo[**P]: ...
                    //
                    // Foo[ParamSpec]  # P: (ParamSpec, /)
                    // ```
                    Type::NominalInstance(nominal)
                        if nominal.has_known_class(db, KnownClass::ParamSpec) =>
                    {
                        return Ok(Type::paramspec_value_callable(
                            db,
                            Parameters::from_annotation(
                                db,
                                env,
                                [
                                    Parameter::positional_only(None)
                                        .with_annotated_type(param_type),
                                ],
                            ),
                        ));
                    }

                    // `A[dynamic]` leaves the parameters unchecked, however many type parameters
                    // `A` has
                    Type::Dynamic(DynamicType::Any) if self.gradual_reading().is_explicit() => {
                        return Ok(Type::paramspec_value_callable(
                            db,
                            Parameters::gradual_form(),
                        ));
                    }

                    _ if reads_bare_parameters => {
                        // Square brackets are optional when `ParamSpec` is the only type variable
                        // being specialized. This means that a single name expression represents a
                        // parameter list with a single parameter. For example,
                        //
                        // ```python
                        // class OnlyParamSpec[**P]: ...
                        //
                        // OnlyParamSpec[int]  # P: (int, /)
                        // ```
                        let parameters = if param_type.is_todo() {
                            Parameters::todo()
                        } else if param_type.is_non_divergent_dynamic() && param_type != Type::any()
                        {
                            // If we ended up with an `Unknown` type here, it almost certainly means
                            // that we already emitted an error elsewhere. Fallback to the more lenient
                            // type.
                            Parameters::unknown()
                        } else {
                            // Preserve cycle placeholders so recursive specializations can
                            // be normalized instead of growing another parameter type.
                            Parameters::from_annotation(
                                db,
                                env,
                                [
                                    Parameter::positional_only(None)
                                        .with_annotated_type(param_type),
                                ],
                            )
                        };
                        return Ok(Type::paramspec_value_callable(db, parameters));
                    }

                    // This is specifically to handle a case where there are more than one type
                    // variables and at least one of them is a `ParamSpec` which is specialized
                    // using `typing.Any`. This isn't explicitly allowed in the spec, but both mypy
                    // and Pyright allows this and the ecosystem report suggested there are usages
                    // of this in the wild e.g., `staticmethod[Any, Any]`. For example,
                    //
                    // ```python
                    // class Foo[**P, T]: ...
                    //
                    // Foo[Any, int]  # P: (Any, /), T: int
                    // ```
                    Type::Dynamic(DynamicType::Any) => {
                        return Ok(Type::paramspec_value_callable(
                            db,
                            Parameters::gradual_form(),
                        ));
                    }

                    // If we ended up with an `Unknown` type here, it almost certainly means
                    // that we already emitted an error elsewhere
                    Type::Dynamic(_) => {
                        return Ok(Type::paramspec_value_callable(db, Parameters::unknown()));
                    }

                    _ => {}
                }
            }

            _ => {}
        }

        if let Some(builder) = self.context.report_lint(&INVALID_TYPE_ARGUMENTS, expr) {
            if self.is_basedpython_file() {
                let mut diagnostic = builder.into_diagnostic(
                    "Type argument for `ParamSpec` must be a parameter list, \
                        such as `(int, str)`, another `ParamSpec`, or `dynamic`",
                );
                let source = source_text(db, self.file());
                diagnostic.help(format_args!(
                    "Write a list of one parameter as `({},)`",
                    &source[expr.range()]
                ));
            } else {
                builder.into_diagnostic(
                    "Type argument for `ParamSpec` must be either \
                        a list of types, `ParamSpec`, `Concatenate`, or `...`",
                );
            }
        }

        Err(())
    }

    /// Infer a subscription and report failures while preserving their recovery types.
    pub(super) fn infer_subscript_expression_types(
        &self,
        subscript: &ast::ExprSubscript,
        value_ty: Type<'db>,
        slice_ty: Type<'db>,
        expr_context: ExprContext,
        tcx: TypeContext<'db>,
    ) -> Result<Type<'db>, Type<'db>> {
        let env = self.program_environment();
        let db = self.db();

        if let Some(origin) = match value_ty {
            Type::SpecialForm(SpecialFormType::Generic) => Some(LegacyGenericOrigin::Generic),
            Type::SpecialForm(SpecialFormType::Protocol) => Some(LegacyGenericOrigin::Protocol),
            _ => None,
        } {
            let arguments = if let ast::Expr::Tuple(tuple) = subscript.slice.as_ref() {
                &*tuple.elts
            } else {
                std::slice::from_ref(subscript.slice.as_ref())
            };
            let has_invalid_unpack_argument = arguments.iter().any(|argument| {
                self.type_expression_flags(argument)
                    .contains(TypeExpressionFlags::INVALID_UNPACK)
            });
            let is_unpacked_typevartuple = |argument: &ast::Expr| {
                let operand = match argument {
                    ast::Expr::Starred(starred) => &*starred.value,
                    ast::Expr::Subscript(subscript)
                        if self.expression_type(&subscript.value)
                            == Type::SpecialForm(SpecialFormType::Unpack) =>
                    {
                        &*subscript.slice
                    }
                    _ => return false,
                };
                let argument_ty = self.expression_type(argument);
                let operand_ty = self.expression_type(operand);
                matches!(
                    argument_ty,
                    Type::TypeVar(typevar) if typevar.is_typevartuple(db)
                ) || matches!(
                    argument_ty.exact_tuple_instance_spec(db).as_deref(),
                    Some(Tuple::Variable(variable))
                        if variable.variable().typevartuple().is_some()
                ) || matches!(
                    operand_ty,
                    Type::NominalInstance(instance)
                        if matches!(
                            instance.known_class(db),
                            Some(KnownClass::TypeVarTuple | KnownClass::ExtensionsTypeVarTuple)
                        )
                )
            };
            // A tuple type can preserve only one variable segment, so count unpacked
            // `TypeVarTuple`s before the argument tuple is lowered to its type.
            let has_multiple_typevartuple_arguments = arguments
                .iter()
                .filter(|argument| is_unpacked_typevartuple(argument))
                .nth(1)
                .is_some();
            if has_multiple_typevartuple_arguments {
                let error = SubscriptError::new(
                    Type::unknown(),
                    SubscriptErrorKind::MultipleTypeVarTuples { origin },
                );
                error.report_diagnostics(&self.context, subscript);
                return Err(error.result_type());
            }
            if has_invalid_unpack_argument {
                let error = SubscriptError::new(
                    Type::unknown(),
                    SubscriptErrorKind::InvalidLegacyGenericArgument {
                        origin,
                        argument_ty: Type::SpecialForm(SpecialFormType::Unpack),
                    },
                );
                error.report_diagnostics(&self.context, subscript);
                return Err(error.result_type());
            }
        }

        // Special typing forms for which subscriptions are context-dependent are parsed here,
        // outside of `Type::subscript`, which is a pure function that doesn't depend on the
        // semantic index or any context-dependent state.
        let subscript_result = match value_ty {
            Type::SpecialForm(SpecialFormType::Generic) => infer_legacy_generic_subscript(
                db,
                env,
                self.index,
                self.scope().file_scope_id(db),
                self.typevar_binding_context,
                slice_ty,
                LegacyGenericOrigin::Generic,
                KnownInstanceType::SubscriptedGeneric,
            ),
            Type::SpecialForm(SpecialFormType::Protocol) => infer_legacy_generic_subscript(
                db,
                env,
                self.index,
                self.scope().file_scope_id(db),
                self.typevar_binding_context,
                slice_ty,
                LegacyGenericOrigin::Protocol,
                KnownInstanceType::SubscriptedProtocol,
            ),
            Type::SpecialForm(SpecialFormType::Concatenate) => {
                // TODO: Add proper support for `Concatenate`
                let mut variables = FxOrderSet::default();
                slice_ty.bind_and_find_all_legacy_typevars(
                    db,
                    env,
                    self.typevar_binding_context,
                    &mut variables,
                );
                Ok(
                    GenericContext::try_from_typevar_instances(db, env, variables)
                        .map_or(Type::unknown(), |context| {
                            Type::Dynamic(DynamicType::UnknownGeneric(context))
                        }),
                )
            }
            // basedpython: a keyword subscript is a `__getitem__` call carrying
            // more than the one index argument — `x[a, z=1]` lowers to
            // `x.__getitem__(a, z=1)`, and is checked as that call. reached only
            // here, so a generic class / alias / special form keeps the
            // specialization reading it was given above
            _ if self.is_basedpython_file() && keyword_subscript_elements(subscript).is_some() => {
                self.infer_keyword_subscript(subscript, value_ty, slice_ty, tcx)
            }
            _ => value_ty.subscript(db, env, slice_ty, expr_context, tcx),
        };

        if let Ok(Type::KnownInstance(
            KnownInstanceType::SubscriptedGeneric(Some(context))
            | KnownInstanceType::SubscriptedProtocol(Some(context)),
        )) = subscript_result
            && let Some(arguments) = subscript.slice.as_tuple_expr()
        {
            check_no_default_after_typevar_tuple(
                &self.context,
                context.variables(db).zip(&arguments.elts),
                |(param, arg)| {
                    param
                        .is_typevartuple(db)
                        .then(|| (param.name(db), arg.range()))
                },
                |(param, arg)| {
                    (param.kind(db) == TypeVarKind::LegacyTypeVar
                        && param.typevar(db).default_type(db, env).is_some())
                    .then(|| (param.name(db), arg.range()))
                },
            );
        }

        subscript_result.map_err(|error| {
            error.report_diagnostics(&self.context, subscript);
            error.result_type()
        })
    }

    /// basedpython: check `x[a, z=1]` as the `x.__getitem__(a, z=1)` call it
    /// lowers to. Every element's type is already inferred — the slice as a
    /// whole was — so this only re-reads them into an argument list.
    fn infer_keyword_subscript(
        &self,
        subscript: &ast::ExprSubscript,
        value_ty: Type<'db>,
        slice_ty: Type<'db>,
        tcx: TypeContext<'db>,
    ) -> Result<Type<'db>, SubscriptError<'db>> {
        let env = self.program_environment();
        let db = self.db();
        let Some(elements) = keyword_subscript_elements(subscript) else {
            return value_ty.subscript(db, env, slice_ty, ast::ExprContext::Load, tcx);
        };
        let arguments: CallArguments<'_, 'db> = elements
            .iter()
            .map(|element| match element {
                ast::Expr::Named(named) => {
                    let ty = self.expression_type(&named.value);
                    match named.label() {
                        Some(label) => (Argument::Keyword(&label.id), Some(ty)),
                        None => (Argument::Positional, Some(ty)),
                    }
                }
                _ => (Argument::Positional, Some(self.expression_type(element))),
            })
            .collect();
        match value_ty.try_call_dunder(db, env, "__getitem__", arguments, tcx) {
            Ok(outcome) => Ok(outcome.return_type(db, env)),
            Err(CallDunderError::PossiblyUnbound { bindings, .. }) => Err(SubscriptError::new(
                bindings.return_type(db, env),
                SubscriptErrorKind::DunderPossiblyUnbound {
                    method: DunderMethod::GetItem,
                    value_ty,
                },
            )),
            Err(CallDunderError::CallError(_, bindings, _)) => Err(SubscriptError::new(
                bindings.return_type(db, env),
                SubscriptErrorKind::KeywordSubscriptCallError { bindings },
            )),
            Err(CallDunderError::MethodNotAvailable) => Err(SubscriptError::new(
                Type::unknown(),
                SubscriptErrorKind::NotSubscriptable {
                    value_ty,
                    method: DunderMethod::GetItem,
                },
            )),
        }
    }

    pub(super) fn infer_slice_expression(&mut self, slice: &ast::ExprSlice) -> Type<'db> {
        let db = self.db();
        let env = self.program_environment();
        let ast::ExprSlice {
            range: _,
            node_index: _,
            lower,
            upper,
            step,
        } = slice;

        let ty_lower = self.infer_optional_expression(lower.as_deref(), TypeContext::default());
        let ty_upper = self.infer_optional_expression(upper.as_deref(), TypeContext::default());
        let ty_step = self.infer_optional_expression(step.as_deref(), TypeContext::default());

        KnownClass::Slice.to_specialized_instance(
            db,
            env,
            &[
                ty_lower.unwrap_or_else(|| Type::none(db, env)),
                ty_upper.unwrap_or_else(|| Type::none(db, env)),
                ty_step.unwrap_or_else(|| Type::none(db, env)),
            ],
        )
    }

    /// Validate a subscript assignment of the form `object[key] = rhs_value`.
    pub(super) fn validate_subscript_assignment(
        &mut self,
        target: &ast::ExprSubscript,
        rhs_value: &ast::Expr,
        object_ty: Type<'db>,
        infer_slice_ty: &mut dyn FnMut(&mut Self, TypeContext<'db>) -> Type<'db>,
        infer_rhs_value: &mut dyn FnMut(&mut Self, TypeContext<'db>) -> Type<'db>,
    ) -> bool {
        let env = self.program_environment();
        let ast::ExprSubscript {
            range: _,
            node_index: _,
            value: object,
            slice,
            ctx: _,
            is_typeof: _,
            is_type_decoration: _,
        } = target;

        let db = self.db();

        self.store_typed_dict_key_expected_type(slice, object_ty);

        // basedpython use-site variance: `Container[out T]` rejects writes
        // outright — the underlying T position in `__setitem__` is
        // contravariant and projects to `Never` under an `out` projection.
        // Emit a focused diagnostic and short-circuit before calling the
        // dunder.
        if instance_has_covariant_projection(self.db(), env, object_ty) {
            let slice_ty = self.infer_expression(slice, TypeContext::default());
            let rhs_ty = infer_rhs_value(self, TypeContext::default());
            if let Some(builder) = self
                .context
                .report_lint(&INVALID_ASSIGNMENT, target.slice.as_ref())
            {
                builder.into_diagnostic(format_args!(
                    "Invalid subscript assignment with key of type `{}` and value of \
                     type `{}` on object of type `{}`",
                    slice_ty.display(self.db(), env),
                    rhs_ty.display(self.db(), env),
                    object_ty.display(self.db(), env),
                ));
            }
            return false;
        }

        let is_valid_assignment = self.validate_subscript_assignment_impl(
            target,
            None,
            object_ty,
            infer_slice_ty,
            rhs_value,
            infer_rhs_value,
            true,
        );

        // Record the constraints for the object of the subscript assignment, if the object is an
        // unannotated collection initializer.
        if self.fluid_specializations_enabled()
            && let Some(collection_def) = self.index.fluid_candidate_binding(object)
            && self.fluid_use_contributes_constraints(collection_def, object)
            && let Some((class_literal, _)) = self.fluid_class_specialization(object_ty)
        {
            let identity_instance =
                Type::instance(db, env, class_literal.identity_specialization(db));
            let collection_generic_context = class_literal.generic_context(db);

            let ast_arguments = [
                ArgOrKeyword::Arg(&target.slice),
                ArgOrKeyword::Arg(rhs_value),
            ];

            let mut call_arguments = CallArguments::positional([Type::unknown(), Type::unknown()]);

            if let Place::Defined(DefinedPlace {
                ty: dunder_callable,
                definedness: boundness,
                ..
            }) = identity_instance
                .member_lookup_with_policy(
                    db,
                    env,
                    "__setitem__",
                    MemberLookupPolicy::NO_INSTANCE_FALLBACK,
                )
                .place
            {
                let identity_bindings = dunder_callable
                    .bindings(db, env)
                    .match_parameters(db, env, &call_arguments)
                    // Perform inference against the type variables on the receiver's generic context.
                    .with_generic_context(db, collection_generic_context);

                // the arguments `__setitem__` receives are the key and the value this target
                // stores, which for a target of an unpacking assignment, a `for` loop or a `with`
                // statement is not `rhs_value` itself but what the store takes from it
                let call_result = self
                    .speculate_without_diagnostics()
                    .infer_and_check_argument_types(
                        ArgumentsIter::synthesized(&ast_arguments),
                        &mut call_arguments,
                        &mut |builder, (index, _, tcx)| {
                            // TODO: The argument types have already been inferred and stored in `call_arguments`.
                            // However, `object` would have been inferred to a be a collection with `Divergent`
                            // element types, meaning the type context for a given argument, by which the inferred
                            // type is keyed, may not be the same as the type context we get here. It is not immediately
                            // clear how to retrieve those types, and so we just re-infer the argument expressions
                            // for simplicity.
                            if index == 0 {
                                infer_slice_ty(builder, tcx)
                            } else {
                                infer_rhs_value(builder, tcx)
                            }
                        },
                        identity_bindings,
                        TypeContext::default(),
                    );

                if let Ok(inferred) = call_result
                    && boundness == Definedness::AlwaysDefined
                {
                    // the constraints on the receiver's generic context formed by the arguments
                    // to this dunder call
                    let constraints: Vec<_> = inferred
                        .into_bindings()
                        .iter_flat()
                        .flat_map(CallableBinding::matching_overloads)
                        .filter_map(|(_, identity_overload)| {
                            identity_overload.merged_specialization(db, env)
                        })
                        .filter_map(|call_specialization| {
                            self.collection_use_constraint_from_specialization(
                                identity_instance,
                                collection_generic_context,
                                call_specialization,
                            )
                        })
                        .collect();

                    let adopt = !constraints.is_empty()
                        && match self.fluid_widening_at_use(
                            collection_def,
                            ast::ExprRef::from(object.as_ref()),
                            &constraints,
                        ) {
                            FluidWidening::Untracked => true,
                            FluidWidening::NoSolution => false,
                            FluidWidening::Widened(widened) => self
                                .speculate_without_diagnostics()
                                .validate_subscript_assignment_impl(
                                    target,
                                    None,
                                    widened,
                                    infer_slice_ty,
                                    rhs_value,
                                    infer_rhs_value,
                                    false,
                                ),
                        };
                    if adopt {
                        self.collection_use_constraints
                            .entry(collection_def)
                            .or_default()
                            .extend(constraints);
                    }
                }
            }
        }

        is_valid_assignment
    }

    /// record the bound a subscript read `a[k]` of a fluid candidate places on its specialization
    ///
    /// a read that gives an element of the candidate, as `list.__getitem__` does with an `int`
    /// key, bounds that element by the type it is expected to give: `x: str = a[0]` holds of a
    /// `list[T]` only where `T` is a `str`, which is the element an empty `a` is inferred to
    /// hold when nothing put into it says otherwise. it is sound to bound the element where the
    /// read is because a read gives only an element something already put in, and what is put in
    /// later is a different element. a read that gives anything else, such as `a[1:]`, can hand
    /// out a view of the candidate that a later put changes under it, and bounds nothing; so do a
    /// read whose key also solves the element and one expected to give `object` or a type with a
    /// gradual part, which holds of every element. nor does a type that names a type variable:
    /// one a method binds means nothing where a class attribute is bound, and a class's own, or
    /// `Self`, would type a collection every specialization of the class shares by each of them
    fn record_fluid_subscript_load(
        &mut self,
        subscript: &ast::ExprSubscript,
        tcx: TypeContext<'db>,
    ) {
        let db = self.db();
        let env = self.program_environment();
        let object = subscript.value.as_ref();
        if !self.fluid_specializations_enabled() {
            return;
        }
        let Some(expected) = tcx.expected_type().filter(|expected| {
            !expected.is_object()
                && !any_over_type(db, env, *expected, false, |ty| {
                    ty.is_dynamic() || matches!(ty, Type::TypeVar(_))
                })
        }) else {
            return;
        };
        let Some(collection_def) = self.index.fluid_candidate_binding(object) else {
            return;
        };
        if !self.fluid_use_contributes_constraints(collection_def, object) {
            return;
        }
        let object_ty = self.expression_type(object);
        let Some((class_literal, _)) = self.fluid_class_specialization(object_ty) else {
            return;
        };
        let Some(collection_generic_context) = class_literal.generic_context(db) else {
            return;
        };
        let identity_instance = Type::instance(db, env, class_literal.identity_specialization(db));
        let Place::Defined(DefinedPlace {
            ty: dunder_callable,
            definedness: Definedness::AlwaysDefined,
            ..
        }) = identity_instance
            .member_lookup_with_policy(
                db,
                env,
                "__getitem__",
                MemberLookupPolicy::NO_INSTANCE_FALLBACK,
            )
            .place
        else {
            return;
        };

        // the overload of `__getitem__` on the identity receiver the key selects, and what the
        // key alone solves of the class's parameters
        let ast_arguments = [ArgOrKeyword::Arg(&subscript.slice)];
        let mut call_arguments = CallArguments::positional([Type::unknown()]);
        let identity_bindings = dunder_callable
            .bindings(db, env)
            .match_parameters(db, env, &call_arguments)
            .with_generic_context(db, Some(collection_generic_context));
        let Ok(inferred) = self
            .speculate_without_diagnostics()
            .infer_and_check_argument_types(
                ArgumentsIter::synthesized(&ast_arguments),
                &mut call_arguments,
                &mut |builder, (_, _, tcx)| builder.infer_expression(&subscript.slice, tcx),
                identity_bindings,
                TypeContext::default(),
            )
        else {
            return;
        };
        let Some((element, from_key)) = inferred
            .into_bindings()
            .iter_flat()
            .flat_map(CallableBinding::matching_overloads)
            .find_map(|(_, overload)| {
                Some((
                    overload.signature.return_ty.as_typevar()?,
                    overload.partial_specialization(db, env)?,
                ))
            })
        else {
            return;
        };
        let unsolved = Type::Dynamic(DynamicType::UnspecializedTypeVar);
        if !collection_generic_context
            .variables(db)
            .any(|typevar| typevar == element)
            || from_key
                .get(db, element)
                .is_some_and(|solved| solved != unsolved)
        {
            return;
        }
        let bound = identity_instance.apply_specialization(
            db,
            collection_generic_context.specialize(
                db,
                collection_generic_context
                    .variables(db)
                    .map(|typevar| {
                        if typevar == element {
                            expected
                        } else {
                            Type::unknown()
                        }
                    })
                    .collect::<Vec<_>>(),
            ),
        );
        let adopt_bound =
            match self.fluid_bounding_at_use(collection_def, ast::ExprRef::from(object), bound) {
                FluidWidening::Untracked => true,
                FluidWidening::NoSolution => false,
                // the read gives what it is expected to under the bounded view, or the bound is
                // one the view's elements already break, and the read is reported against the
                // view it had
                FluidWidening::Widened(bounded) => {
                    let slice_ty = self.expression_type(&subscript.slice);
                    bounded
                        .subscript(db, env, slice_ty, ExprContext::Load, TypeContext::default())
                        .is_ok_and(|read| read.is_assignable_to(db, env, expected))
                }
            };
        if adopt_bound {
            self.record_fluid_context_adoption(collection_def, object, object_ty, bound);
        }
    }

    #[expect(clippy::too_many_arguments)]
    fn validate_subscript_assignment_impl(
        &mut self,
        target: &ast::ExprSubscript,
        full_object_ty: Option<&SubscriptedType<'db>>,
        object_ty: Type<'db>,
        infer_slice_ty: &mut dyn FnMut(&mut Self, TypeContext<'db>) -> Type<'db>,
        rhs_value_node: &ast::Expr,
        infer_rhs_value: &mut dyn FnMut(&mut Self, TypeContext<'db>) -> Type<'db>,
        emit_diagnostic: bool,
    ) -> bool {
        let env = self.program_environment();
        let db = self.db();

        let receiver = SubscriptedType::new(object_ty);
        let attach_original_type_info = |diagnostic: &mut LintDiagnosticGuard| {
            if let Some(full_object_ty) = full_object_ty {
                full_object_ty.add_note(db, env, diagnostic);
            }
        };

        // Aliases must use the same union and TypedDict checks as their underlying types.
        match object_ty.resolve_type_alias(db) {
            Type::Union(union) => {
                let mut infer_slice_ty = MultiInferenceGuard::new(infer_slice_ty);
                let mut infer_rhs_value = MultiInferenceGuard::new(infer_rhs_value);

                // Perform loud inference without type context, as there may be multiple
                // equally applicable type contexts for each union member.
                infer_slice_ty.infer_loud(self, TypeContext::default());
                infer_rhs_value.infer_loud(self, TypeContext::default());

                // Note that we use a loop here instead of .all(…) to avoid short-circuiting.
                // We need to keep iterating to emit all diagnostics.
                let mut valid = true;
                for element_ty in union.elements(db) {
                    valid &= self.validate_subscript_assignment_impl(
                        target,
                        full_object_ty.or(Some(&receiver)),
                        *element_ty,
                        &mut |builder, tcx| infer_slice_ty.infer_silent(builder, tcx),
                        rhs_value_node,
                        &mut |builder, tcx| infer_rhs_value.infer_silent(builder, tcx),
                        emit_diagnostic,
                    );
                }

                valid
            }

            Type::Intersection(intersection) => {
                let mut infer_slice_ty = MultiInferenceGuard::new(infer_slice_ty);
                let mut infer_rhs_value = MultiInferenceGuard::new(infer_rhs_value);

                // an intersection with nothing but negative elements — `object & ~int`, from
                // `if not isinstance(x, int)` — still has a positive bound, because everything
                // is an `object`. iterating the positive elements alone would visit nothing at
                // all here, which leaves the slice and the assigned value never inferred out
                // loud. the read side of a subscript takes the same fallback
                let mut check_positive_elements = |emit_diagnostic_and_short_circuit| {
                    let mut valid = false;
                    for element_ty in intersection.positive_elements_or_object(db) {
                        valid |= self.validate_subscript_assignment_impl(
                            target,
                            full_object_ty.or(Some(&receiver)),
                            element_ty,
                            &mut |builder, tcx| infer_slice_ty.infer_silent(builder, tcx),
                            rhs_value_node,
                            &mut |builder, tcx| infer_rhs_value.infer_silent(builder, tcx),
                            emit_diagnostic_and_short_circuit,
                        );

                        if valid || emit_diagnostic_and_short_circuit {
                            // Otherwise, perform loud inference with the narrowed type context, or the
                            // type context of the first failing element.
                            infer_slice_ty.infer_loud(self, infer_slice_ty.last_tcx());
                            infer_rhs_value.infer_loud(self, infer_rhs_value.last_tcx());
                            break;
                        }
                    }

                    valid
                };

                // Perform an initial check of all elements. If the assignment is valid
                // for at least one element, we do not emit any diagnostics. Otherwise,
                // we re-run the check and emit a diagnostic on the first failing element.
                let valid = check_positive_elements(false);
                if !valid {
                    check_positive_elements(true);
                }

                valid
            }

            Type::EnumComplement(complement) => self.validate_subscript_assignment_impl(
                target,
                full_object_ty,
                complement.remaining_literal_union(db, env),
                infer_slice_ty,
                rhs_value_node,
                infer_rhs_value,
                emit_diagnostic,
            ),

            Type::TypedDict(typed_dict) => {
                // As an optimization, prevent calling `__setitem__` on (unions of) large `TypedDict`s, and
                // validate the assignment ourselves. This also allows us to emit better diagnostics.

                let mut valid = true;
                let slice_ty = infer_slice_ty(self, TypeContext::default());
                let Some(keys) = string_literal_values(db, slice_ty) else {
                    // Check if the key has a valid type. We only allow string literals, a union of string literals,
                    // or a dynamic type like `Any`. We can do this by checking assignability to `LiteralString`,
                    // but we need to exclude `LiteralString` itself. This check would technically allow weird key
                    // types like `LiteralString & Any` to pass, but it does not need to be perfect. We would just
                    // fail to provide the "can only be subscripted with a string literal key" hint in that case.

                    if slice_ty.is_dynamic() {
                        return true;
                    }

                    if slice_ty.is_assignable_to(db, env, KnownClass::Str.to_instance(db, env))
                        && let Some(expected_ty) = typed_dict.arbitrary_key_mutation_type(db, env)
                    {
                        let rhs_value_ty =
                            infer_rhs_value(self, TypeContext::preference(Some(expected_ty)));
                        if rhs_value_ty.is_assignable_to(db, env, expected_ty) {
                            return true;
                        }

                        if emit_diagnostic
                            && let Some(builder) = self
                                .context
                                .report_lint(&INVALID_ASSIGNMENT, rhs_value_node)
                        {
                            let mut diagnostic = builder.into_diagnostic(format_args!(
                                "Cannot assign value of type `{}` to key of type `{}` \
                                on TypedDict `{}`",
                                rhs_value_ty.display(db, env),
                                slice_ty.display(db, env),
                                object_ty.display(db, env),
                            ));
                            diagnostic.set_primary_annotation_message(format_args!(
                                "Expected value assignable to `{}`",
                                expected_ty.display(db, env)
                            ));
                            attach_original_type_info(&mut diagnostic);
                        }
                        return false;
                    }

                    let rhs_value_ty = infer_rhs_value(self, TypeContext::default());
                    let assigned_d = rhs_value_ty.display(db, env);
                    let value_d = object_ty.display(db, env);

                    if slice_ty.is_assignable_to(db, env, Type::literal_string())
                        && !slice_ty.is_equivalent_to(db, env, Type::literal_string())
                    {
                        if let Some(builder) = self
                            .context
                            .report_lint(&INVALID_ASSIGNMENT, target.slice.as_ref())
                        {
                            let mut diagnostic = builder.into_diagnostic(format_args!(
                                "Cannot assign value of type `{assigned_d}` to key of type `{}` \
                                on TypedDict `{value_d}`",
                                slice_ty.display(db, env)
                            ));
                            attach_original_type_info(&mut diagnostic);
                        }
                    } else {
                        // With explicit extra items, a string key reaches this branch if it might
                        // overwrite a read-only item. Keep that error under `invalid-typed-dict-key`.
                        // A closed TypedDict with no writable fields also has no valid destination.
                        let openness = typed_dict.openness(db);
                        let lint = if openness.explicit_extra_items().is_some()
                            || (openness.is_closed()
                                && typed_dict
                                    .items(db)
                                    .values()
                                    .all(TypedDictField::is_read_only))
                        {
                            &INVALID_TYPED_DICT_KEY
                        } else {
                            typed_dict_subscript_key_lint(&self.context, slice_ty)
                        };
                        if let Some(builder) = self.context.report_lint(lint, &*target.slice) {
                            let mut diagnostic = builder.into_diagnostic(format_args!(
                                "TypedDict `{value_d}` can only be subscripted \
                                with a string literal key, got key of type `{}`.",
                                slice_ty.display(db, env)
                            ));
                            attach_original_type_info(&mut diagnostic);
                        }
                    }

                    return false;
                };

                // We may need to infer the value multiple times for distinct keys.
                let mut key_count = 0;
                let mut infer_rhs_value = MultiInferenceGuard::new(infer_rhs_value);

                for key in keys {
                    // Infer the value with type context.
                    let item = typed_dict.item(db, key);
                    let value_ty = infer_rhs_value.infer_silent(
                        self,
                        TypeContext::preference(item.as_ref().map(|item| item.declared_ty)),
                    );

                    if item.is_some() {
                        key_count += 1;
                    }
                    valid &= TypedDictKeyAssignment {
                        context: &self.context,
                        typed_dict,
                        full_object_ty,
                        key,
                        value_ty,
                        typed_dict_node: target.value.as_ref().into(),
                        key_node: target.slice.as_ref().into(),
                        value_node: rhs_value_node.into(),
                        assignment_kind: TypedDictAssignmentKind::Subscript,
                        emit_diagnostic,
                    }
                    .validate();
                }

                // Perform loud inference with type context if there is a single key.
                if key_count == 1 {
                    infer_rhs_value.infer_loud(self, infer_rhs_value.last_tcx());
                } else {
                    infer_rhs_value.infer_loud(self, TypeContext::default());
                }

                valid
            }

            _ => {
                let ast_arguments = [
                    ArgOrKeyword::Arg(&target.slice),
                    ArgOrKeyword::Arg(rhs_value_node),
                ];

                let mut call_arguments =
                    CallArguments::positional([Type::unknown(), Type::unknown()]);

                let mut infer_argument_ty =
                    |builder: &mut Self, (argument_index, _, tcx): ArgExpr<'db, '_>| {
                        match argument_index {
                            0 => infer_slice_ty(builder, tcx),
                            1 => infer_rhs_value(builder, tcx),
                            _ => unreachable!(),
                        }
                    };

                let Err(call_dunder_err) = self.infer_and_try_call_dunder(
                    object_ty,
                    "__setitem__",
                    MemberLookupPolicy::NO_INSTANCE_FALLBACK,
                    ArgumentsIter::synthesized(&ast_arguments),
                    &mut call_arguments,
                    &mut infer_argument_ty,
                    TypeContext::default(),
                ) else {
                    return true;
                };

                match call_dunder_err {
                    CallDunderError::PossiblyUnbound { .. } => {
                        if emit_diagnostic
                            && let Some(builder) = self
                                .context
                                .report_lint(&POSSIBLY_MISSING_IMPLICIT_CALL, target)
                        {
                            let mut diagnostic = builder.into_diagnostic(format_args!(
                                "Method `__setitem__` of type `{}` may be missing",
                                object_ty.display(db, env),
                            ));
                            attach_original_type_info(&mut diagnostic);
                        }
                        false
                    }
                    CallDunderError::CallError(_, bindings, _)
                        if let Some(reasons) = bindings.only_applications_not_evaluated(db) =>
                    {
                        if emit_diagnostic {
                            report_applications_not_evaluated(&self.context, target, &reasons);
                        }
                        false
                    }
                    CallDunderError::CallError(call_error_kind, bindings, _) => {
                        let slice_ty = bindings.type_for_argument(&call_arguments, 0);
                        let rhs_value_ty = bindings.type_for_argument(&call_arguments, 1);

                        match call_error_kind {
                            CallErrorKind::NotCallable => {
                                if emit_diagnostic
                                    && let Some(builder) =
                                        self.context.report_lint(&NOT_CALLABLE, target)
                                {
                                    let mut diagnostic = builder.into_diagnostic(format_args!(
                                        "Method `__setitem__` of type `{}` is not callable \
                                             on object of type `{}`",
                                        bindings.callable_type().display(db, env),
                                        object_ty.display(db, env),
                                    ));
                                    attach_original_type_info(&mut diagnostic);
                                }
                            }
                            CallErrorKind::BindingError => {
                                if let Some(typed_dict) = object_ty.as_typed_dict() {
                                    if let Some(key) = slice_ty.as_string_literal() {
                                        let key = key.value(db);
                                        TypedDictKeyAssignment {
                                            context: &self.context,
                                            typed_dict,
                                            full_object_ty,
                                            key,
                                            value_ty: rhs_value_ty,
                                            typed_dict_node: target.value.as_ref().into(),
                                            key_node: target.slice.as_ref().into(),
                                            value_node: rhs_value_node.into(),
                                            assignment_kind: TypedDictAssignmentKind::Subscript,
                                            emit_diagnostic: true,
                                        }
                                        .validate();
                                    }
                                } else {
                                    if emit_diagnostic
                                        && let Some(builder) = self.context.report_lint(
                                            &INVALID_ASSIGNMENT,
                                            target.range.cover(rhs_value_node.range()),
                                        )
                                    {
                                        let settings =
                                            DisplaySettings::from_possibly_ambiguous_types(
                                                db,
                                                env,
                                                [rhs_value_ty, object_ty, slice_ty],
                                            );
                                        let assigned_d =
                                            rhs_value_ty.display_with(db, env, settings.clone());
                                        let object_d =
                                            object_ty.display_with(db, env, settings.clone());

                                        let mut diagnostic = builder.into_diagnostic(format_args!(
                                            "Invalid subscript assignment with key of type `{}` \
                                            and value of type `{assigned_d}` \
                                            on object of type `{object_d}`",
                                            slice_ty.display_with(db, env, settings),
                                        ));

                                        // Special diagnostic for dictionaries
                                        if let Some([expected_key_ty, expected_value_ty]) =
                                            object_ty
                                                .known_specialization(db, env, KnownClass::Dict)
                                                .map(|s| s.types(db))
                                        {
                                            if !slice_ty.is_assignable_to(db, env, *expected_key_ty)
                                            {
                                                diagnostic.annotate(
                                                    self.context
                                                        .secondary(target.slice.as_ref())
                                                        .message(format_args!(
                                                            "Expected key of type `{}`, got `{}`",
                                                            expected_key_ty.display(db, env),
                                                            slice_ty.display(db, env),
                                                        )),
                                                );
                                            }

                                            if !rhs_value_ty.is_assignable_to(
                                                db,
                                                env,
                                                *expected_value_ty,
                                            ) {
                                                diagnostic.annotate(
                                                    self.context.secondary(rhs_value_node).message(
                                                        format_args!(
                                                            "Expected value of type `{}`, got `{}`",
                                                            expected_value_ty.display(db, env),
                                                            rhs_value_ty.display(db, env),
                                                        ),
                                                    ),
                                                );
                                            }
                                        }

                                        attach_original_type_info(&mut diagnostic);
                                    }
                                }
                            }
                            CallErrorKind::PossiblyNotCallable => {
                                if emit_diagnostic
                                    && let Some(builder) =
                                        self.context.report_lint(&NOT_CALLABLE, target)
                                {
                                    let mut diagnostic = builder.into_diagnostic(format_args!(
                                        "Method `__setitem__` of type `{}` may not be callable \
                                        on object of type `{}`",
                                        bindings.callable_type().display(db, env),
                                        object_ty.display(db, env),
                                    ));
                                    attach_original_type_info(&mut diagnostic);
                                }
                            }
                        }
                        false
                    }
                    CallDunderError::MethodNotAvailable => {
                        if emit_diagnostic
                            && let Some(builder) =
                                self.context.report_lint(&INVALID_ASSIGNMENT, target)
                        {
                            let mut diagnostic = builder.into_diagnostic(format_args!(
                                "Cannot assign to a subscript on an object of type `{}`",
                                object_ty.display(db, env),
                            ));
                            attach_original_type_info(&mut diagnostic);

                            // If it's a user-defined class, suggest adding a `__setitem__` method.
                            if object_ty
                                .as_nominal_instance()
                                .and_then(|instance| {
                                    instance.class(db, env).static_class_literal(db)
                                })
                                .and_then(|class_literal| {
                                    let file = class_literal.program_file(db);
                                    file_to_module(db, file.resolver_file(db))
                                })
                                .and_then(|module| module.search_path(db))
                                .is_some_and(ty_module_resolver::SearchPath::is_first_party)
                            {
                                diagnostic.help(format_args!(
                                    "Consider adding a `__setitem__` method to `{}`.",
                                    object_ty.display(db, env),
                                ));
                            } else {
                                diagnostic.info(format_args!(
                                    "`{}` does not have a `__setitem__` method.",
                                    object_ty.display(db, env),
                                ));
                            }
                        }
                        false
                    }
                }
            }
        }
    }

    /// Validate a subscript deletion of the form `del object[key]`.
    fn validate_subscript_deletion(
        &self,
        target: &ast::ExprSubscript,
        object_ty: Type<'db>,
        slice_ty: Type<'db>,
    ) {
        self.validate_subscript_deletion_impl(target, None, object_ty, slice_ty);
    }

    fn validate_subscript_deletion_impl(
        &self,
        target: &'ast ast::ExprSubscript,
        full_object_ty: Option<&SubscriptedType<'db>>,
        object_ty: Type<'db>,
        slice_ty: Type<'db>,
    ) {
        let env = self.program_environment();
        let db = self.db();

        let receiver = SubscriptedType::new(object_ty);
        let attach_original_type_info = |diagnostic: &mut LintDiagnosticGuard| {
            if let Some(full_object_ty) = full_object_ty {
                full_object_ty.add_note(db, env, diagnostic);
            }
        };

        match object_ty {
            Type::Union(union) => {
                for element_ty in union.elements(db) {
                    self.validate_subscript_deletion_impl(
                        target,
                        full_object_ty.or(Some(&receiver)),
                        *element_ty,
                        slice_ty,
                    );
                }
            }

            Type::Intersection(intersection) => {
                // an intersection with nothing but negative elements — `object & ~int`, from
                // `if not isinstance(x, int)` — still has a positive bound, because everything
                // is an `object`. iterating the positive elements alone visits nothing at all
                // there, so the deletion went unchecked and nothing was reported. the store and
                // read sides of a subscript both take the same fallback
                let mut any_valid = false;
                let mut first = None;
                for element_ty in intersection.positive_elements_or_object(db) {
                    first.get_or_insert(element_ty);
                    if self.can_delete_subscript(element_ty, slice_ty) {
                        any_valid = true;
                        break;
                    }
                }

                // If none are valid, emit a diagnostic for the first failing element
                if !any_valid && let Some(element_ty) = first {
                    self.validate_subscript_deletion_impl(
                        target,
                        full_object_ty.or(Some(&receiver)),
                        element_ty,
                        slice_ty,
                    );
                }
            }

            Type::EnumComplement(complement) => self.validate_subscript_deletion_impl(
                target,
                full_object_ty,
                complement.remaining_literal_union(db, env),
                slice_ty,
            ),

            _ => {
                if let Type::TypedDict(typed_dict) = object_ty {
                    // Known undeclared keys can only refer to explicit extra items, so they can be
                    // deleted whenever those items are mutable. An arbitrary string key could
                    // instead refer to any declared field, so deletion is only safe when all
                    // possible fields are optional and mutable.
                    let can_delete_extra_literals = typed_dict
                        .explicit_extra_items(db)
                        .is_some_and(|extra_items| !extra_items.is_read_only())
                        && string_literal_values(db, slice_ty).is_some_and(|mut literals| {
                            literals.all(|literal| !typed_dict.items(db).contains_key(literal))
                        });
                    let can_delete_arbitrary_key =
                        slice_ty.is_assignable_to(db, env, KnownClass::Str.to_instance(db, env))
                            && typed_dict.supports_arbitrary_key_deletion(db);
                    if can_delete_extra_literals || can_delete_arbitrary_key {
                        return;
                    }
                }

                let Err(err) = object_ty.try_call_dunder(
                    db,
                    env,
                    "__delitem__",
                    CallArguments::positional([slice_ty]),
                    TypeContext::default(),
                ) else {
                    return;
                };

                match err {
                    CallDunderError::PossiblyUnbound { .. } => {
                        if let Some(builder) = self
                            .context
                            .report_lint(&POSSIBLY_MISSING_IMPLICIT_CALL, target)
                        {
                            let mut diagnostic = builder.into_diagnostic(format_args!(
                                "Method `__delitem__` of type `{}` may be missing",
                                object_ty.display(db, env),
                            ));
                            attach_original_type_info(&mut diagnostic);
                        }
                    }
                    CallDunderError::CallError(_, bindings, _)
                        if let Some(reasons) = bindings.only_applications_not_evaluated(db) =>
                    {
                        report_applications_not_evaluated(&self.context, target, &reasons);
                    }
                    CallDunderError::CallError(call_error_kind, bindings, _) => {
                        match call_error_kind {
                            CallErrorKind::NotCallable => {
                                if let Some(builder) =
                                    self.context.report_lint(&NOT_CALLABLE, target)
                                {
                                    let mut diagnostic = builder.into_diagnostic(format_args!(
                                        "Method `__delitem__` of type `{}` \
                                        is not callable on object of type `{}`",
                                        bindings.callable_type().display(db, env),
                                        object_ty.display(db, env),
                                    ));
                                    attach_original_type_info(&mut diagnostic);
                                }
                            }
                            CallErrorKind::BindingError => {
                                // For deletions of string literal keys on `TypedDict`, provide
                                // a more detailed diagnostic.
                                if let Some(typed_dict) = object_ty.as_typed_dict() {
                                    if let Some(string_literal) = slice_ty.as_string_literal() {
                                        let key = string_literal.value(db);
                                        let items = typed_dict.items(db);

                                        if let Some(field) = items.get(key) {
                                            // Key exists but is read-only or required (i.e.,
                                            // can't be deleted).
                                            report_cannot_delete_typed_dict_key(
                                                &self.context,
                                                (&*target.slice).into(),
                                                typed_dict,
                                                key,
                                                Some(field),
                                                if field.is_read_only() {
                                                    TypedDictDeleteErrorKind::ReadOnlyKey
                                                } else {
                                                    TypedDictDeleteErrorKind::RequiredKey
                                                },
                                            );
                                        } else if typed_dict
                                            .explicit_extra_items(db)
                                            .is_some_and(TypedDictExtraItems::is_read_only)
                                        {
                                            report_cannot_delete_typed_dict_key(
                                                &self.context,
                                                (&*target.slice).into(),
                                                typed_dict,
                                                key,
                                                None,
                                                TypedDictDeleteErrorKind::ReadOnlyExtraItem,
                                            );
                                        } else {
                                            // Key doesn't exist.
                                            report_cannot_delete_typed_dict_key(
                                                &self.context,
                                                (&*target.slice).into(),
                                                typed_dict,
                                                key,
                                                None,
                                                TypedDictDeleteErrorKind::UnknownKey,
                                            );
                                        }
                                    } else {
                                        // Non-string-literal key on `TypedDict`.
                                        if let Some(builder) =
                                            self.context.report_lint(&INVALID_ARGUMENT_TYPE, target)
                                        {
                                            let mut diagnostic =
                                                builder.into_diagnostic(format_args!(
                                                    "Method `__delitem__` of type `{}` \
                                                    cannot be called with key of type \
                                                    `{}` on object of type `{}`",
                                                    bindings.callable_type().display(db, env),
                                                    slice_ty.display(db, env),
                                                    object_ty.display(db, env),
                                                ));
                                            attach_original_type_info(&mut diagnostic);
                                        }
                                    }
                                } else {
                                    // Non-`TypedDict` object
                                    if let Some(builder) =
                                        self.context.report_lint(&INVALID_ARGUMENT_TYPE, target)
                                    {
                                        let mut diagnostic = builder.into_diagnostic(format_args!(
                                            "Method `__delitem__` of type `{}` cannot \
                                            be called with key of type `{}` on \
                                            object of type `{}`",
                                            bindings.callable_type().display(db, env),
                                            slice_ty.display(db, env),
                                            object_ty.display(db, env),
                                        ));
                                        attach_original_type_info(&mut diagnostic);
                                    }
                                }
                            }
                            CallErrorKind::PossiblyNotCallable => {
                                if let Some(builder) =
                                    self.context.report_lint(&NOT_CALLABLE, target)
                                {
                                    let mut diagnostic = builder.into_diagnostic(format_args!(
                                        "Method `__delitem__` of type `{}` may not be \
                                        callable on object of type `{}`",
                                        bindings.callable_type().display(db, env),
                                        object_ty.display(db, env),
                                    ));
                                    attach_original_type_info(&mut diagnostic);
                                }
                            }
                        }
                    }
                    CallDunderError::MethodNotAvailable => {
                        report_not_subscriptable(&self.context, target, object_ty, "__delitem__");
                    }
                }
            }
        }
    }

    /// Check if a type supports subscript deletion (has `__delitem__`).
    fn can_delete_subscript(&self, object_ty: Type<'db>, slice_ty: Type<'db>) -> bool {
        let db = self.db();
        object_ty
            .try_call_dunder(
                db,
                self.program_environment(),
                "__delitem__",
                CallArguments::positional([slice_ty]),
                TypeContext::default(),
            )
            .is_ok()
    }

    /// Infer the contents of `Annotated[T, metadata, ...]` for value, type, and annotation
    /// expressions. The first argument supplies the type and any annotation qualifiers;
    /// metadata is checked as ordinary expressions and does not affect the returned type.
    ///
    /// Type and annotation callers use this result directly. The value-expression caller
    /// wraps it in an `Annotated` object type.
    ///
    /// Return `None` if there is no first argument, so value inference can distinguish a
    /// missing type from a type that infers to `Unknown`.
    pub(super) fn parse_subscription_of_annotated_special_form<T>(
        &mut self,
        subscript: &ast::ExprSubscript,
        infer_first_argument: impl FnOnce(&mut Self, &ast::Expr) -> T,
    ) -> Option<T> {
        let slice = &*subscript.slice;
        let arguments = match slice {
            ast::Expr::Tuple(tuple) => tuple.elts.as_slice(),
            argument => std::slice::from_ref(argument),
        };

        if arguments.len() < 2 {
            report_invalid_arguments_to_annotated(&self.context, subscript);
        }

        let Some((first_argument, metadata)) = arguments.split_first() else {
            self.infer_expression(slice, TypeContext::default());
            return None;
        };

        let previous_in_type_alias = self
            .context
            .inference_flags
            .replace(InferenceFlags::IN_TYPE_ALIAS, false);
        self.infer_as_evaluated(|builder| {
            for metadata_element in metadata {
                builder.infer_expression(metadata_element, TypeContext::default());
            }
        });
        self.context
            .inference_flags
            .set(InferenceFlags::IN_TYPE_ALIAS, previous_in_type_alias);

        Some(infer_first_argument(self, first_argument))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LegacyGenericContextError<'db> {
    /// It's invalid to subscript `Generic` or `Protocol` with this type.
    InvalidArgument(Type<'db>),
    /// It's invalid to subscript `Generic` or `Protocol` with a variadic tuple type.
    /// We should emit a diagnostic for this, but we don't yet.
    VariadicTupleArguments,
    /// A duplicate typevar was provided.
    DuplicateTypevar(&'db str),
    /// A `TypeVarTuple` was provided but not unpacked.
    ///
    /// The generic context is available when the argument is a bound `TypeVarTuple` and is used
    /// to avoid cascading errors during recovery.
    TypeVarTupleMustBeUnpacked(Option<GenericContext<'db>>),
}

/// Validate the type arguments to `Generic[...]` or `Protocol[...]`, returning
/// either the resulting [`GenericContext`] or a [`SubscriptError`].
#[expect(clippy::too_many_arguments)]
fn infer_legacy_generic_subscript<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    index: &'db SemanticIndex<'db>,
    file_scope_id: FileScopeId,
    typevar_binding_context: Option<Definition<'db>>,
    slice_ty: Type<'db>,
    origin: LegacyGenericOrigin,
    wrap_ok: impl FnOnce(Option<GenericContext<'db>>) -> KnownInstanceType<'db>,
) -> Result<Type<'db>, SubscriptError<'db>> {
    match legacy_generic_class_context(
        db,
        env,
        index,
        file_scope_id,
        typevar_binding_context,
        slice_ty,
    ) {
        Ok(context) => Ok(Type::KnownInstance(wrap_ok(context))),
        Err(LegacyGenericContextError::InvalidArgument(argument_ty)) => Err(SubscriptError::new(
            Type::unknown(),
            SubscriptErrorKind::InvalidLegacyGenericArgument {
                origin,
                argument_ty,
            },
        )),
        Err(LegacyGenericContextError::DuplicateTypevar(typevar_name)) => Err(SubscriptError::new(
            Type::unknown(),
            SubscriptErrorKind::DuplicateTypevar {
                origin,
                typevar_name,
            },
        )),
        Err(LegacyGenericContextError::TypeVarTupleMustBeUnpacked(generic_context)) => {
            Err(SubscriptError::new(
                generic_context.map_or(Type::unknown(), |generic_context| {
                    Type::KnownInstance(wrap_ok(Some(generic_context)))
                }),
                SubscriptErrorKind::TypeVarTupleNotUnpacked { origin },
            ))
        }
        Err(LegacyGenericContextError::VariadicTupleArguments) => Ok(Type::unknown()),
    }
}

/// Parse the type arguments to `Generic[...]` or `Protocol[...]` and validate
/// that each argument is a type variable.
fn legacy_generic_class_context<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    index: &'db SemanticIndex<'db>,
    file_scope_id: FileScopeId,
    typevar_binding_context: Option<Definition<'db>>,
    typevars: Type<'db>,
) -> Result<Option<GenericContext<'db>>, LegacyGenericContextError<'db>> {
    let typevars_class_tuple_spec = typevars.exact_tuple_instance_spec(db);

    let unpacked_typevars;
    let typevars = if let Some(tuple_spec) = typevars_class_tuple_spec.as_deref() {
        match tuple_spec {
            Tuple::Fixed(typevars) => typevars.elements_slice(),
            Tuple::Variable(variable) => {
                if let VariableSegment::TypeVarTuple(typevartuple) = variable.variable() {
                    unpacked_typevars = variable
                        .iter_prefix_elements()
                        .chain(std::iter::once(Type::TypeVar(typevartuple)))
                        .chain(variable.iter_suffix_elements())
                        .collect::<Vec<_>>();
                    &unpacked_typevars
                } else {
                    return Err(LegacyGenericContextError::VariadicTupleArguments);
                }
            }
        }
    } else {
        std::slice::from_ref(&typevars)
    };

    let mut validated_typevars = FxOrderSet::default();
    for ty in typevars {
        let argument_ty = *ty;
        if let Type::KnownInstance(KnownInstanceType::TypeVar(typevar)) = argument_ty {
            let bound = bind_typevar(db, index, file_scope_id, typevar_binding_context, typevar)
                .ok_or(LegacyGenericContextError::InvalidArgument(argument_ty))?;
            if bound.is_typevartuple(db) {
                validated_typevars.insert(bound);
                return Err(LegacyGenericContextError::TypeVarTupleMustBeUnpacked(Some(
                    GenericContext::from_typevar_instances(db, env, validated_typevars),
                )));
            }
            if !validated_typevars.insert(bound) {
                return Err(LegacyGenericContextError::DuplicateTypevar(
                    typevar.name(db),
                ));
            }
        } else if let Type::TypeVar(bound) = argument_ty
            && bound.is_typevartuple(db)
        {
            if !validated_typevars.insert(bound) {
                return Err(LegacyGenericContextError::DuplicateTypevar(bound.name(db)));
            }
        } else if let Type::NominalInstance(instance) = argument_ty
            && matches!(
                instance.known_class(db),
                Some(KnownClass::TypeVarTuple | KnownClass::ExtensionsTypeVarTuple)
            )
        {
            return Err(LegacyGenericContextError::TypeVarTupleMustBeUnpacked(None));
        } else {
            return Err(LegacyGenericContextError::InvalidArgument(argument_ty));
        }
    }
    Ok(GenericContext::try_from_typevar_instances(
        db,
        env,
        validated_typevars,
    ))
}

/// Returns `true` if `object_ty` is an instance of a generic class whose
/// specialization carries a covariant (`out`) use-site projection on any of
/// its typevars. Used by `validate_subscript_assignment` to short-circuit
/// writes — a covariantly-projected typevar appears in the `__setitem__`
/// value parameter (a contravariant position), and projects to `Never`,
/// so no assignment can succeed.
fn instance_has_covariant_projection<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    object_ty: Type<'db>,
) -> bool {
    use ruff_python_ast::helpers::UseSiteVariance;

    let Some(instance) = object_ty.as_nominal_instance() else {
        return false;
    };
    let crate::types::ClassType::Generic(alias) = instance.class(db, env) else {
        return false;
    };
    alias
        .specialization(db)
        .projections(db)
        .iter()
        .any(|p| matches!(p, Some(UseSiteVariance::Out)))
}

/// Symmetric helper for contravariant (`in`) projection — used by subscript
/// READS to reject calls to `__getitem__`.
fn instance_has_contravariant_projection<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    object_ty: Type<'db>,
) -> bool {
    use ruff_python_ast::helpers::UseSiteVariance;

    let Some(instance) = object_ty.as_nominal_instance() else {
        return false;
    };
    let crate::types::ClassType::Generic(alias) = instance.class(db, env) else {
        return false;
    };
    alias
        .specialization(db)
        .projections(db)
        .iter()
        .any(|p| matches!(p, Some(UseSiteVariance::In)))
}
