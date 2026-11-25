use crate::{
    reachability::evaluate_reachability_with_cache,
    types::{
        BindingContext, KnownClass, KnownInstanceType, LintDiagnosticGuard, Truthiness, Type,
        TypeContext, TypeVarBoundOrConstraints, TypeVarKind, TypeVarVariance,
        class::{ClassLiteral, StaticClassLiteral},
        context::InferContext,
        diagnostic::{
            INVALID_LEGACY_TYPE_VARIABLE, INVALID_PARAMSPEC, INVALID_TYPE_VARIABLE_BOUND,
            INVALID_TYPE_VARIABLE_CONSTRAINTS, INVALID_TYPE_VARIABLE_DEFAULT,
            MISMATCHED_PARAMSPEC_NAME, MISMATCHED_TYPEVAR_NAME, MISMATCHED_TYPEVARTUPLE_NAME,
            report_mismatched_type_name,
        },
        infer::{
            InferenceFlags, TypeExpressionFlags, TypeInferenceBuilder,
            builder::{BoundOrConstraintsNodes, DeclaredAndInferredType, DeferredExpressionState},
            original_class_type,
        },
        typevar::{
            BoundScopeViolation, DeclaredEnd, TypeVarBoundOrConstraintsEvaluation,
            TypeVarConstraints, TypeVarDefaultEvaluation, TypeVarIdentity, TypeVarInstance,
            TypeVarLowerBoundEvaluation, bound_scope_violation_for,
        },
        visitor::find_over_type,
    },
};
use ruff_db::{
    diagnostic::{Annotation, Span},
    parsed::parsed_module,
};
use ruff_python_ast::{self as ast, PythonVersion};
use ruff_text_size::{Ranged, TextRange};
use ty_python_core::{
    definition::{Definition, DefinitionKind},
    scope::NodeWithScopeKind,
};

/// basedpython: whether a type parameter's bound is the top parameters form `(*: *, **: *)`,
/// which makes the type variable range over parameter lists rather than types.
fn is_top_parameters_bound(bound: Option<&ast::Expr>) -> bool {
    bound.is_some_and(ast::helpers::is_top_parameters_form)
}

/// The types a type variable is constrained to, when what follows its name is a set of discrete
/// constraints rather than an upper bound.
///
/// basedpython writes that set as a type mapping, `T in (int, str)`; python has no separate
/// spelling, so there any parenthesized tuple after the `:` is one. A basedpython mapping that is
/// not a tuple is a set of one member, which every caller rejects for being too small.
fn constraint_set_nodes(
    type_var: &ast::TypeParamTypeVar,
    is_basedpython: bool,
) -> Option<&[ast::Expr]> {
    let bound = type_var.bound.as_deref()?;
    if is_basedpython && !type_var.is_type_mapping {
        return None;
    }
    match bound {
        ast::Expr::Tuple(tuple) if tuple.parenthesized => Some(&tuple.elts),
        _ if is_basedpython => Some(std::slice::from_ref(bound)),
        _ => None,
    }
}

/// basedpython: why a bound range `Lower..Upper` admits nothing worth writing.
///
/// Either end may name a type parameter, so the range is judged against what those parameters
/// could be rather than against the names themselves.
enum RangeVerdict<'db> {
    /// No specialization puts anything in the range, the ends read at their widest.
    Uninhabited { lower: Type<'db>, upper: Type<'db> },
    /// Something is in the range, but only when the named parameter is `Never` — every call
    /// would then be rejected from one side or the other.
    OnlyNever { lower: Type<'db>, upper: Type<'db> },
}

impl<'db, 'ast> TypeInferenceBuilder<'db, 'ast> {
    pub(super) fn is_basedpython_file(&self) -> bool {
        self.source_type().is_basedpython()
    }

    pub(super) fn source_type(&self) -> ast::PySourceType {
        self.file().source_type(self.db())
    }

    /// basedpython: the innermost `extension` declaration enclosing the
    /// current scope, when inference is inside an extension body
    pub(super) fn enclosing_extension(&self) -> Option<StaticClassLiteral<'db>> {
        let db = self.db();
        for (_, scope) in self.index.ancestor_scopes(self.scope().file_scope_id(db)) {
            let Some(class) = scope.node().as_class() else {
                continue;
            };
            if !class.node(self.module()).is_extension() {
                continue;
            }
            let definition = self.index.expect_single_definition(class);
            if let Some(ClassLiteral::Static(literal)) = original_class_type(db, definition)
                && literal.is_extension(db)
            {
                return Some(literal);
            }
        }
        None
    }

    pub(super) fn infer_typevar_definition(
        &mut self,
        node: &ast::TypeParamTypeVar,
        definition: Definition<'db>,
    ) {
        let ast::TypeParamTypeVar {
            range: _,
            node_index: _,
            name,
            lower_bound,
            bound,
            is_type_mapping: _,
            default,
            variance,
            is_reified: _,
            is_some_hole: _,
        } = node;

        let db = self.db();

        let is_by = self.is_basedpython_file();
        // basedpython: a bound of the top parameters form `(*: *, **: *)` makes T a
        // ParamSpec-shaped type variable. detect early so the bound itself isn't evaluated as a
        // type expression — it denotes a parameter list, not a type
        let is_parameters_bound = is_by && is_top_parameters_bound(bound.as_deref());
        let bound_or_constraint = if is_parameters_bound {
            None
        } else if let Some(constraints) = constraint_set_nodes(node, is_by) {
            if constraints.len() < 2 {
                if let Some(expr) = bound.as_deref()
                    && let Some(builder) = self
                        .context
                        .report_lint(&INVALID_TYPE_VARIABLE_CONSTRAINTS, expr)
                {
                    builder.into_diagnostic("TypeVar must have at least two constrained types");
                }
                None
            } else {
                Some(TypeVarBoundOrConstraintsEvaluation::LazyConstraints)
            }
        } else if bound.is_some() {
            Some(TypeVarBoundOrConstraintsEvaluation::LazyUpperBound)
        } else {
            None
        };
        // basedpython: a bound range needs a plain upper end to bound it. the parser guarantees
        // the syntax is `.by`-only, but `T: int..(*: *, **: *)` still gets this far, and dropping
        // its lower end without a word would leave a confusing downstream error
        let lower_bound_evaluation = lower_bound.as_deref().and_then(|lower_expr| {
            if is_by
                && matches!(
                    bound_or_constraint,
                    Some(TypeVarBoundOrConstraintsEvaluation::LazyUpperBound)
                )
            {
                return Some(TypeVarLowerBoundEvaluation::Lazy);
            }
            if let Some(builder) = self
                .context
                .report_lint(&INVALID_TYPE_VARIABLE_BOUND, lower_expr)
            {
                builder.into_diagnostic(
                    "TypeVar bound range requires a plain upper bound as its upper end",
                );
            }
            None
        });
        if bound_or_constraint.is_some() || lower_bound_evaluation.is_some() || default.is_some() {
            self.deferred.insert(definition);
        }
        let explicit_variance = variance.map(|v| match v {
            ast::Variance::Covariant => TypeVarVariance::Covariant,
            ast::Variance::Contravariant => TypeVarVariance::Contravariant,
            ast::Variance::Invariant => TypeVarVariance::Invariant,
        });
        let kind = if is_parameters_bound {
            TypeVarKind::Pep695ParamSpec
        } else {
            TypeVarKind::Pep695TypeVar
        };
        let identity = TypeVarIdentity::new(db, &name.id, Some(definition), kind);
        let ty = Type::KnownInstance(KnownInstanceType::TypeVar(TypeVarInstance::new(
            db,
            identity,
            bound_or_constraint,
            lower_bound_evaluation,
            explicit_variance,
            default.as_deref().map(|_| TypeVarDefaultEvaluation::Lazy),
        )));
        self.add_declaration_with_binding(
            node.into(),
            definition,
            &DeclaredAndInferredType::are_the_same_type(ty),
        );
    }

    pub(super) fn infer_typevar_deferred(
        &mut self,
        definition: Definition<'db>,
        node: &'ast ast::TypeParamTypeVar,
    ) {
        let env = self.program_environment();
        let ast::TypeParamTypeVar {
            range: _,
            node_index: _,
            name,
            lower_bound,
            bound,
            is_type_mapping: _,
            default,
            variance: _,
            is_reified: _,
            is_some_hole: _,
        } = node;
        // basedpython: skip type-expression inference for a top-parameters bound — it denotes a
        // parameter list, not a type
        if self.is_basedpython_file() && is_top_parameters_bound(bound.as_deref()) {
            // a lower bound is meaningless here, but it still needs a type: every expression in
            // the definition region must be inferred
            if let Some(lower_expr) = lower_bound.as_deref() {
                let _ = self.infer_type_expression(lower_expr);
            }
            if let Some(default_expr) = default.as_deref() {
                let _ = self.infer_type_expression(default_expr);
                let _ = name;
            }
            return;
        }
        let ast::TypeParamTypeVar {
            range: _,
            node_index: _,
            name,
            lower_bound,
            bound,
            is_type_mapping: _,
            default,
            variance: _,
            is_reified: _,
            is_some_hole: _,
        } = node;

        let db = self.db();

        let is_by = self.is_basedpython_file();
        let previous_deferred_state =
            self.replace_deferred_state(DeferredExpressionState::Deferred);
        let bound_node = bound.as_deref();
        let bound_or_constraints = if let Some(constraints) = constraint_set_nodes(node, is_by) {
            let constraint_tys: Box<[Type<'_>]> = constraints
                .iter()
                .map(|expr| {
                    let constraint = self.infer_type_expression(expr);
                    if constraint.has_typevar_or_typevar_instance(db, env)
                        && let Some(builder) = self
                            .context
                            .report_lint(&INVALID_TYPE_VARIABLE_CONSTRAINTS, expr)
                    {
                        builder.into_diagnostic("TypeVar constraint cannot be generic");
                    }
                    constraint
                })
                .collect();

            // the tuple holding the set is a node of its own, and so needs a type; a mapping
            // written as a bare type *is* its single member, already inferred above
            if let Some(bound_expr @ ast::Expr::Tuple(_)) = bound_node {
                let tuple_ty = Type::heterogeneous_tuple(db, env, constraint_tys.clone());
                self.store_expression_type(bound_expr, tuple_ty);
            }
            // Mirror the `< 2` guard from `infer_typevar_definition` to avoid
            // cascading `invalid-type-variable-default` diagnostics.
            if constraint_tys.len() < 2 {
                None
            } else {
                Some(TypeVarBoundOrConstraints::Constraints(
                    TypeVarConstraints::new(db, constraint_tys),
                ))
            }
        } else {
            match bound_node {
                // in .by files, `T: (int, str)` is an upper bound of type `tuple[int, str]`.
                // (the `is_anon_named_tuple` form `T: (name: int, age: str)` is the
                // anonymous-named-tuple type expression — defer to `infer_type_expression`
                // which routes it to the synthesized `NamedTuple` class)
                Some(bound_expr @ ast::Expr::Tuple(t))
                    if is_by && t.parenthesized && !t.is_anon_named_tuple =>
                {
                    let elem_tys: Box<[Type<'_>]> = t
                        .elts
                        .iter()
                        .map(|expr| self.infer_type_expression(expr))
                        .collect();
                    let bound_ty = Type::heterogeneous_tuple(db, env, elem_tys);
                    self.store_expression_type(bound_expr, bound_ty);
                    Some(TypeVarBoundOrConstraints::UpperBound(bound_ty))
                }
                Some(expr) => {
                    let bound_ty = self.infer_type_variable_bound(expr, Some(definition));
                    Some(TypeVarBoundOrConstraints::UpperBound(bound_ty))
                }
                None => None,
            }
        };
        // basedpython: the lower end of a bound range is always inferred, even when the range was
        // rejected above, so that every expression in the definition region has a type
        let lower_bound_ty = lower_bound.as_deref().map(|lower_expr| {
            let lower_ty =
                self.infer_type_variable_bound_end(lower_expr, "lower", Some(definition));
            // Either end may name another type parameter, and at the declaration nothing says
            // what that parameter is. Two readings answer two different questions.
            //
            // Widest — the lower end at its floor, the upper end at its ceiling — asks whether
            // *any* specialization makes the range inhabited. `def f[T, R: T..int]` passes: `T`
            // could be `bool`.
            //
            // Narrowest for the lower end — at its ceiling — asks whether any specialization
            // leaves room for something other than `Never`. `def f[T: str, R: T..int]` fails
            // that: `str` and `int` share no value, so only `T = Never` inhabits the range and
            // every call of `f` is rejected from one side or the other. A declaration nothing can
            // use is reported where it is written.
            let range_verdict = match bound_or_constraints {
                Some(TypeVarBoundOrConstraints::UpperBound(upper_ty)) => {
                    let upper_widest =
                        upper_ty.with_typevars_at_declared_end(db, env, DeclaredEnd::Ceiling);
                    let lower_widest =
                        lower_ty.with_typevars_at_declared_end(db, env, DeclaredEnd::Floor);
                    if !lower_widest.is_assignable_to(db, env, upper_widest) {
                        Some(RangeVerdict::Uninhabited {
                            lower: lower_widest,
                            upper: upper_widest,
                        })
                    } else if lower_ty
                        .with_typevars_at_declared_end(db, env, DeclaredEnd::Ceiling)
                        .is_disjoint_from(db, env, upper_widest)
                    {
                        Some(RangeVerdict::OnlyNever {
                            lower: lower_ty,
                            upper: upper_ty,
                        })
                    } else {
                        None
                    }
                }
                _ => None,
            };
            if let Some(verdict) = range_verdict
                && let Some(builder) = self
                    .context
                    .report_lint(&INVALID_TYPE_VARIABLE_BOUND, lower_expr)
            {
                match verdict {
                    RangeVerdict::OnlyNever { lower, upper } => {
                        let mut diagnostic = builder.into_diagnostic(format_args!(
                            "TypeVar bound range `{lower}..{upper}` is inhabited only by `Never`",
                            lower = lower.display(db, env),
                            upper = upper.display(db, env),
                        ));
                        diagnostic.info(format_args!(
                            "no specialization of `{lower}` leaves room below `{upper}`",
                            lower = lower.display(db, env),
                            upper = upper.display(db, env),
                        ));
                    }
                    RangeVerdict::Uninhabited { lower, upper } => {
                        let mut diagnostic = builder.into_diagnostic(format_args!(
                            "TypeVar lower bound `{lower}` is not assignable to its upper bound `{upper}`",
                            lower = lower.display(db, env),
                            upper = upper.display(db, env),
                        ));
                        diagnostic.info(
                            "no type satisfies this bound range, so the type variable cannot be specialized",
                        );
                    }
                }
            }
            (lower_expr, lower_ty)
        });
        if let Some(default_expr) = default.as_deref() {
            let default_ty = self.infer_type_expression(default_expr);
            // the default is a specialization like any other, so it has to sit above the lower
            // end too — `validate_typevar_default` only knows about the upper end
            if let Some((lower_expr, lower_ty)) = lower_bound_ty
                && !lower_ty
                    .with_typevars_at_declared_end(db, env, DeclaredEnd::Floor)
                    .is_assignable_to(db, env, default_ty)
                && let Some(builder) = self
                    .context
                    .report_lint(&INVALID_TYPE_VARIABLE_DEFAULT, default_expr)
            {
                let mut diagnostic = builder.into_diagnostic(
                    "TypeVar default is not assignable from the TypeVar's lower bound",
                );
                diagnostic.annotate(
                    self.context
                        .secondary(lower_expr)
                        .message(format_args!("Lower bound of `{name}`", name = name.id)),
                );
            }
            if !self.check_default_for_outer_scope_typevars(default_ty, default_expr, &name.id) {
                let bound_node = bound_node.map(|n| match constraint_set_nodes(node, is_by) {
                    Some(constraints) => BoundOrConstraintsNodes::Constraints(constraints),
                    None => BoundOrConstraintsNodes::Bound(n),
                });
                self.validate_typevar_default(
                    Some(&name.id),
                    bound_or_constraints,
                    default_ty,
                    default_expr,
                    bound_node,
                );
            }
        }
        self.deferred_state = previous_deferred_state;
    }

    /// Infer a type variable's upper bound, reporting a diagnostic if it names a type variable
    /// it may not name.
    ///
    /// `definition` is the type parameter the bound belongs to, and is `None` for a legacy
    /// `TypeVar(bound=...)`, which has no type-parameter list to be positioned in.
    pub(super) fn infer_type_variable_bound(
        &mut self,
        bound: &ast::Expr,
        definition: Option<Definition<'db>>,
    ) -> Type<'db> {
        self.infer_type_variable_bound_end(bound, "upper", definition)
    }

    /// Infer one end of a type variable's bound, named by `end` in any diagnostic. basedpython
    /// bound ranges `T: Lower..Upper` have two ends; every other form has only an upper bound.
    ///
    /// A bound may name a type parameter that is already in scope where it is written — an
    /// earlier entry in the same list, or one belonging to an enclosing list — so what is
    /// reported here is the scope rule, not the mere presence of a type variable. The same rule
    /// decides whether the bound is kept at all; see `bound_scope_violation_for`.
    fn infer_type_variable_bound_end(
        &mut self,
        bound: &ast::Expr,
        end: &str,
        definition: Option<Definition<'db>>,
    ) -> Type<'db> {
        let env = self.program_environment();
        let previously_in_type_variable_bound = self
            .context
            .inference_flags
            .replace(InferenceFlags::IN_TYPE_VARIABLE_BOUND, true);
        let bound_ty = self.infer_type_expression(bound);
        self.context.inference_flags.set(
            InferenceFlags::IN_TYPE_VARIABLE_BOUND,
            previously_in_type_variable_bound,
        );

        // a bound with no declaring type parameter is a legacy `TypeVar(bound=...)`: it has no
        // list for a name to be earlier in, so every type variable it mentions is out of scope
        let kind = match definition {
            Some(definition) => bound_scope_violation_for(self.db(), env, definition, bound_ty),
            None => bound_ty
                .has_non_self_typevar_or_typevar_instance(self.db(), env)
                .then_some(BoundScopeViolation::out_of_scope()),
        };

        if let Some(violation) = kind
            && let Some(builder) = self
                .context
                .report_lint(&INVALID_TYPE_VARIABLE_BOUND, bound)
        {
            let db = self.db();
            match violation {
                BoundScopeViolation::OutOfScope => {
                    builder.into_diagnostic(format_args!("TypeVar {end} bound cannot be generic"));
                }
                BoundScopeViolation::SelfReference => {
                    builder.into_diagnostic(format_args!(
                        "TypeVar {end} bound cannot reference the type parameter it bounds"
                    ));
                }
                BoundScopeViolation::LaterInList(referenced) => {
                    builder.into_diagnostic(format_args!(
                        "TypeVar {end} bound cannot reference later type parameter `{name}`",
                        name = referenced.name(db),
                    ));
                }
            }
        }

        bound_ty
    }

    /// Validate that a `TypeVar`'s default is compatible with its bound or constraints.
    pub(super) fn validate_typevar_default(
        &mut self,
        name: Option<&str>,
        bound_or_constraints: Option<TypeVarBoundOrConstraints<'db>>,
        default_ty: Type<'db>,
        default_node: &ast::Expr,
        bound_or_constraints_nodes: Option<BoundOrConstraintsNodes<'ast>>,
    ) {
        let env = self.program_environment();
        let Some(bound_or_constraints) = bound_or_constraints else {
            return;
        };

        let db = self.db();

        // a bound naming another type parameter is not a type yet, so it is read at its loosest:
        // every parameter it names at that parameter's own ceiling. a default outside even that
        // is outside the bound under every specialization, and one inside it is left to the
        // specialization to judge
        let bound_or_constraints = match bound_or_constraints {
            TypeVarBoundOrConstraints::UpperBound(bound) => TypeVarBoundOrConstraints::UpperBound(
                bound.with_typevars_at_declared_end(db, env, DeclaredEnd::Ceiling),
            ),
            constraints @ TypeVarBoundOrConstraints::Constraints(_) => constraints,
        };

        // Normalize both typevar representations into a `TypeVarInstance` so they
        // follow the same compatibility rules:
        // - `Type::KnownInstance(TypeVar(..))` for legacy `typing.TypeVar(...)` values
        // - `Type::TypeVar(..)` for bound in-scope type parameters (for example, PEP 695)
        let default_typevar = match default_ty {
            Type::KnownInstance(KnownInstanceType::TypeVar(typevar)) => Some(typevar),
            Type::TypeVar(bound_typevar) => Some(bound_typevar.typevar(db)),
            _ => None,
        };

        let not_assignable_message =
            "TypeVar default is not assignable to the TypeVar's upper bound";

        let not_assignable_to_upper_bound = || {
            self.context
                .report_lint(&INVALID_TYPE_VARIABLE_DEFAULT, default_node)
                .map(|builder| {
                    let mut diagnostic = builder.into_diagnostic(not_assignable_message);
                    if let Some(BoundOrConstraintsNodes::Bound(bound)) = bound_or_constraints_nodes
                    {
                        let secondary = self.context.secondary(bound);
                        let secondary = if let Some(name) = name {
                            secondary.message(format_args!("Upper bound of `{name}`"))
                        } else {
                            secondary.message("Upper bound of outer TypeVar")
                        };
                        diagnostic.annotate(secondary);
                    }
                    diagnostic
                })
        };

        let inconsistent_with_constraints = || {
            self.context
                .report_lint(&INVALID_TYPE_VARIABLE_DEFAULT, default_node)
                .map(|builder| {
                    let mut diagnostic = builder.into_diagnostic(
                        "TypeVar default is inconsistent \
                                    with the TypeVar's constraints",
                    );
                    if let Some(BoundOrConstraintsNodes::Constraints([first, .., last])) =
                        bound_or_constraints_nodes
                    {
                        let secondary = self
                            .context
                            .secondary(TextRange::new(first.start(), last.end()));
                        let secondary = if let Some(name) = name {
                            secondary.message(format_args!("Constraints of `{name}`"))
                        } else {
                            secondary.message("Constraints of outer TypeVar")
                        };
                        diagnostic.annotate(secondary);
                    }
                    diagnostic
                })
        };

        if let Some(default_typevar) = default_typevar {
            let default_name = default_typevar.name(db);

            // Annotate the diagnostic with the definition span of the default TypeVar.
            let annotate_default_definition = |diagnostic: &mut LintDiagnosticGuard<'_, '_>| {
                if let Some(definition) = default_typevar.definition(db) {
                    diagnostic.annotate(
                        Annotation::secondary(Span::from(definition.full_range(
                            db,
                            &parsed_module(db, definition.python_file(db)).load(db),
                        )))
                        .message(format_args!("`{default_name}` defined here")),
                    );
                }
            };

            match bound_or_constraints {
                TypeVarBoundOrConstraints::UpperBound(outer_bound) => {
                    // Default TypeVar's upper bound must be assignable to outer's bound.
                    // If the default has constraints, all constraints must be assignable
                    // to the outer bound.
                    if let Some(default_constraints) = default_typevar.constraints(db, env) {
                        for constraint in default_constraints {
                            if !constraint.is_assignable_to(db, env, outer_bound) {
                                if let Some(mut diagnostic) = not_assignable_to_upper_bound() {
                                    annotate_default_definition(&mut diagnostic);
                                    if let Some(name) = name {
                                        diagnostic.set_primary_annotation_message(format_args!(
                                            "Constraint `{constraint}` of default \
                                            `{default_name}` is not assignable to upper \
                                            bound of `{name}`",
                                            constraint = constraint.display(db, env),
                                        ));
                                        diagnostic.set_concise_message(format_args!(
                                            "Default `{default_name}` of TypeVar `{name}` \
                                            is not assignable to upper bound `{bound}` \
                                            of `{name}` because constraint `{constraint}` \
                                            of `{default_name}` is not assignable to \
                                            `{bound}`",
                                            bound = outer_bound.display(db, env),
                                            constraint = constraint.display(db, env),
                                        ));
                                    } else {
                                        diagnostic.set_primary_annotation_message(format_args!(
                                            "Constraint `{constraint}` of `{default_name}` is \
                                            not assignable to upper bound `{bound}` of \
                                            outer TypeVar",
                                            constraint = constraint.display(db, env),
                                            bound = outer_bound.display(db, env),
                                        ));
                                        diagnostic.set_concise_message(format_args!(
                                            "Default of TypeVar is not assignable its upper \
                                            bound `{bound}` because constraint `{constraint}` \
                                            of `{default_name}` is not assignable to `{bound}`",
                                            bound = outer_bound.display(db, env),
                                            constraint = constraint.display(db, env),
                                        ));
                                    }
                                }
                                break;
                            }
                        }
                    } else {
                        let default_bound = default_typevar
                            .upper_bound(db, env)
                            .unwrap_or_else(Type::object);
                        if !default_bound.is_assignable_to(db, env, outer_bound) {
                            if let Some(mut diagnostic) = not_assignable_to_upper_bound() {
                                annotate_default_definition(&mut diagnostic);
                                if let Some(name) = name {
                                    diagnostic.set_primary_annotation_message(format_args!(
                                        "Upper bound `{default_bound}` of default \
                                            `{default_name}` is not assignable to upper \
                                            bound of `{name}`",
                                        default_bound = default_bound.display(db, env),
                                    ));
                                    diagnostic.set_concise_message(format_args!(
                                        "Default `{default_name}` of TypeVar `{name}` \
                                            is not assignable to upper bound `{bound}` \
                                            of `{name}` because its upper bound \
                                            `{default_bound}` is not assignable to \
                                            `{bound}`",
                                        bound = outer_bound.display(db, env),
                                        default_bound = default_bound.display(db, env),
                                    ));
                                } else {
                                    diagnostic.set_primary_annotation_message(format_args!(
                                        "Upper bound `{default_bound}` of default \
                                            `{default_name}` is not assignable to upper \
                                            bound of outer TypeVar",
                                        default_bound = default_bound.display(db, env),
                                    ));
                                    diagnostic.set_concise_message(format_args!(
                                        "TypeVar default `{default_name}` is not \
                                            assignable to upper bound `{bound}` \
                                            because upper bound of `{default_name}`
                                            (`{default_bound}`) is not assignable
                                            to `{bound}`",
                                        bound = outer_bound.display(db, env),
                                        default_bound = default_bound.display(db, env),
                                    ));
                                }
                            }
                        }
                    }
                }
                TypeVarBoundOrConstraints::Constraints(outer_constraints) => {
                    // TypeVar default with constrained outer.
                    let outer = outer_constraints.elements(db);
                    if let Some(default_constraints) = default_typevar.constraints(db, env) {
                        // Default has constraints: outer constraints must be a superset.
                        for default_constraint in default_constraints {
                            if !outer
                                .iter()
                                .any(|o| default_constraint.is_equivalent_to(db, env, *o))
                            {
                                if let Some(mut diagnostic) = inconsistent_with_constraints() {
                                    annotate_default_definition(&mut diagnostic);
                                    if let Some(name) = name {
                                        diagnostic.set_primary_annotation_message(format_args!(
                                            "Constraint `{constraint}` of default \
                                                `{default_name}` is not one of the constraints \
                                                of `{name}`",
                                            constraint = default_constraint.display(db, env),
                                        ));
                                        diagnostic.set_concise_message(format_args!(
                                            "Default `{default_name}` of TypeVar `{name}` \
                                                is inconsistent with its constraints \
                                                `{name}` because constraint `{constraint}` of \
                                                `{default_name}` is not one of the constraints \
                                                of `{name}`",
                                            constraint = default_constraint.display(db, env),
                                        ));
                                    } else {
                                        diagnostic.set_primary_annotation_message(format_args!(
                                            "Constraint `{constraint}` of outer TypeVar default \
                                                `{default_name}` is not one of the constraints \
                                                of the outer TypeVar",
                                            constraint = default_constraint.display(db, env),
                                        ));
                                        diagnostic.set_concise_message(format_args!(
                                            "Default `{default_name}` of outer TypeVar is \
                                            inconsistent with the constraints of the outer \
                                            TypeVar because constraint `{constraint}` of \
                                            default `{default_name}` is not one of the \
                                            constraints of the outer TypeVar",
                                            constraint = default_constraint.display(db, env),
                                        ));
                                    }
                                }
                                break;
                            }
                        }
                    } else {
                        // A non-constrained default TypeVar (bounded or unbounded) is
                        // incompatible with a constrained outer TypeVar per the typing spec.
                        if let Some(mut diagnostic) = inconsistent_with_constraints() {
                            annotate_default_definition(&mut diagnostic);
                            if let Some(default_bound) = default_typevar.upper_bound(db, env) {
                                diagnostic.set_primary_annotation_message(
                                    "Bounded TypeVar cannot be used as the default \
                                    for a constrained TypeVar",
                                );
                                diagnostic.info(format_args!(
                                    "`{default_name}` has bound `{default_bound}` but is not constrained",
                                    default_bound = default_bound.display(db, env),
                                ));
                            } else {
                                diagnostic.set_primary_annotation_message(
                                    "Unbounded TypeVar cannot be used as the default \
                                    for a constrained TypeVar",
                                );
                                diagnostic.info(format_args!(
                                    "`{default_name}` has no bound or constraints",
                                ));
                            }
                        }
                    }
                }
            }
            return;
        }

        // Concrete default type checks.
        match bound_or_constraints {
            TypeVarBoundOrConstraints::UpperBound(bound) => {
                if !default_ty.is_assignable_to(db, env, bound) {
                    if let Some(mut diagnostic) = not_assignable_to_upper_bound() {
                        if let Some(name) = name {
                            diagnostic.set_primary_annotation_message(format_args!(
                                "Default of `{name}`"
                            ));
                        } else {
                            diagnostic.set_primary_annotation_message("TypeVar default");
                        }
                        diagnostic.set_concise_message(not_assignable_message);
                    }
                }
            }
            TypeVarBoundOrConstraints::Constraints(constraints) => {
                if default_ty != Type::any()
                    && !constraints
                        .elements(db)
                        .iter()
                        .any(|c| default_ty.is_equivalent_to(db, env, *c))
                {
                    if let Some(mut diagnostic) = inconsistent_with_constraints() {
                        if let Some(name) = name {
                            diagnostic.set_primary_annotation_message(format_args!(
                                "`{default}` is not one of the constraints of `{name}`",
                                default = default_ty.display(db, env),
                            ));
                        } else {
                            diagnostic.set_primary_annotation_message(format_args!(
                                "`{default}` is not one of the constraints",
                                default = default_ty.display(db, env),
                            ));
                        }
                    }
                }
            }
        }
    }

    /// Check if a PEP 695 type parameter's default references type variables from an outer scope.
    ///
    /// Returns `true` if such a reference was found and a diagnostic was emitted,
    /// indicating that further default validation should be skipped.
    ///
    /// Note: this only handles PEP 695 type parameters in function and type alias scopes.
    /// Class type parameter scopes are skipped here because out-of-scope references
    /// are validated at the class level via `report_invalid_typevar_default_reference`.
    /// Legacy `TypeVar`s are validated by `check_legacy_typevar_defaults`.
    fn check_default_for_outer_scope_typevars(
        &self,
        default_ty: Type<'db>,
        default_node: &ast::Expr,
        typevar_name: &str,
    ) -> bool {
        let db = self.db();

        // Determine the expected binding context from the current type parameter scope.
        // Only check function and type alias scopes; class scopes are handled separately
        // when processing the class definition.
        let expected_binding_def = match self.scope().node(db) {
            NodeWithScopeKind::FunctionTypeParameters(function) => {
                self.index.expect_single_definition(function)
            }
            NodeWithScopeKind::TypeAliasTypeParameters(type_alias) => {
                self.index.expect_single_definition(type_alias)
            }
            _ => return false,
        };
        let expected_binding = BindingContext::Definition(expected_binding_def);

        let outer_tv = find_over_type(db, self.program_environment(), default_ty, false, |ty| {
            if let Type::TypeVar(bound_tv) = ty
                && bound_tv.binding_context(db) != expected_binding
            {
                Some(bound_tv)
            } else {
                None
            }
        });

        let Some(outer_tv) = outer_tv else {
            return false;
        };
        let outer_typevar = outer_tv.typevar(db);
        let outer_name = outer_typevar.name(db);
        let Some(builder) = self
            .context
            .report_lint(&INVALID_TYPE_VARIABLE_DEFAULT, default_node)
        else {
            return false;
        };
        let mut diagnostic = builder.into_diagnostic(format_args!(
            "Invalid default for type parameter `{typevar_name}`"
        ));
        diagnostic.set_primary_annotation_message(format_args!(
            "`{outer_name}` is a type parameter bound in an outer scope"
        ));
        diagnostic.set_concise_message(format_args!(
            "Type parameter `{typevar_name}` cannot use \
                outer-scope type parameter `{outer_name}` as its default"
        ));
        if let Some(definition) = outer_typevar.definition(db) {
            diagnostic.annotate(
                Annotation::secondary(Span::from(
                    definition
                        .full_range(db, &parsed_module(db, definition.python_file(db)).load(db)),
                ))
                .message(format_args!("`{outer_name}` defined here")),
            );
        }
        diagnostic.info("See https://typing.python.org/en/latest/spec/generics.html#scoping-rules");

        true
    }

    pub(super) fn infer_paramspec_definition(
        &mut self,
        node: &ast::TypeParamParamSpec,
        definition: Definition<'db>,
    ) {
        let ast::TypeParamParamSpec {
            range: _,
            node_index: _,
            name,
            bound,
            default,
            is_reified: _,
        } = node;

        let db = self.db();

        if bound.is_some() || default.is_some() {
            self.deferred.insert(definition);
        }
        let identity = TypeVarIdentity::new(
            db,
            &name.id,
            Some(definition),
            TypeVarKind::double_starred_type_param(self.source_type()),
        );
        // a PEP-695 `ParamSpec` has no bounds or constraints; basedpython's keyword-variadic
        // pack does — `**Kwargs: int` bounds every field, `**Kwargs: **{"a": int}` the whole
        // pack — and the parser only accepts one in a `.by` file
        let ty = Type::KnownInstance(KnownInstanceType::TypeVar(TypeVarInstance::new(
            db,
            identity,
            bound
                .as_deref()
                .map(|_| TypeVarBoundOrConstraintsEvaluation::LazyUpperBound),
            None, // _lower_bound
            None, // explicit_variance
            default.as_deref().map(|_| TypeVarDefaultEvaluation::Lazy),
        )));
        self.add_declaration_with_binding(
            node.into(),
            definition,
            &DeclaredAndInferredType::are_the_same_type(ty),
        );
    }

    pub(super) fn infer_paramspec_deferred(&mut self, node: &ast::TypeParamParamSpec) {
        let env = self.program_environment();
        let ast::TypeParamParamSpec {
            range: _,
            node_index: _,
            name,
            bound,
            default,
            is_reified: _,
        } = node;
        let previous_deferred_state =
            self.replace_deferred_state(DeferredExpressionState::Deferred);
        // basedpython: `**Kwargs: int` / `**Kwargs: **{"a": int}` — evaluated here so that
        // `lazy_bound` can read it back
        if let Some(bound) = bound.as_deref() {
            let bound_ty = self.infer_pack_bound(bound);
            // the whole-pack form names the shape the pack must have, so the bound has to be
            // something with fields. `*Ts: *int` gets the equivalent rejection from the starred
            // type expression itself, which has a tuple to fall back on; a `**` bound has none
            if matches!(bound, ast::Expr::Starred(_))
                && bound_ty.as_typed_dict().is_none()
                && let Some(builder) = self
                    .context
                    .report_lint(&INVALID_TYPE_VARIABLE_BOUND, bound)
            {
                builder.into_diagnostic(format_args!(
                    "The whole-pack bound of a keyword-variadic pack must be a dict literal \
                     type or a `TypedDict`, not `{}`",
                    bound_ty.display(self.db(), env),
                ));
            }
        }
        if let Some(default) = default.as_deref() {
            let kind = TypeVarKind::double_starred_type_param(self.source_type());
            self.infer_paramspec_default(default, Some(&name.id), kind);
        }
        self.deferred_state = previous_deferred_state;
    }

    /// basedpython: infers the upper bound of a variadic pack — `*Ts: int` / `*Ts: *(int, str)`
    /// on a `TypeVarTuple`, `**Kwargs: int` / `**Kwargs: **{"a": int}` on a keyword-variadic
    /// pack.
    ///
    /// [`InferenceFlags::IN_PACK_BOUND`] is what lets the double-starred whole-pack form
    /// resolve here: outside a pack's bound and outside a `**kwargs` annotation, a `**` type
    /// expression has no meaning.
    ///
    /// Unlike an ordinary bound, a pack's is not an interval on the pack's own value, so it never
    /// reaches the constraint set. That is why it may not name another type parameter, even one
    /// that is in scope: the check that enforces it walks members one at a time and has nowhere
    /// to record a relation, so accepting the bound would leave every member unchecked.
    fn infer_pack_bound(&mut self, bound: &ast::Expr) -> Type<'db> {
        let previous = self.context.inference_flags;
        self.context.inference_flags |=
            InferenceFlags::IN_PACK_BOUND | InferenceFlags::IN_TYPE_VARIABLE_BOUND;
        let bound_ty = self.infer_type_expression(bound);
        self.context.inference_flags = previous;

        if bound_ty.has_non_self_typevar_or_typevar_instance(self.db(), self.program_environment())
            && let Some(builder) = self
                .context
                .report_lint(&INVALID_TYPE_VARIABLE_BOUND, bound)
        {
            builder.into_diagnostic("A variadic pack's bound cannot be generic");
        }

        bound_ty
    }

    /// `kind` is what the parameter the default is for declares: a `ParamSpec`, or a basedpython
    /// keyword-variadic pack
    pub(super) fn infer_paramspec_default(
        &mut self,
        default_expr: &ast::Expr,
        paramspec_name: Option<&str>,
        kind: TypeVarKind,
    ) {
        let previously_allowed_paramspec = self
            .context
            .inference_flags
            .replace(InferenceFlags::ALLOW_PARAMSPEC_TYPE_EXPR, true);
        self.infer_paramspec_default_impl(default_expr, paramspec_name, kind);
        self.context.inference_flags.set(
            InferenceFlags::ALLOW_PARAMSPEC_TYPE_EXPR,
            previously_allowed_paramspec,
        );
    }

    fn infer_paramspec_default_impl(
        &mut self,
        default_expr: &ast::Expr,
        paramspec_name: Option<&str>,
        kind: TypeVarKind,
    ) {
        let db = self.db();

        match default_expr {
            // a `ParamSpec`'s default may spell a parameter list of its own. a keyword-variadic
            // pack's may only name another pack: its fields are named, and neither form names them
            ast::Expr::EllipsisLiteral(ellipsis) => {
                let ty = self.infer_ellipsis_literal_expression(ellipsis);
                self.store_expression_type(default_expr, ty);
                if !kind.is_keyword_variadic() {
                    return;
                }
            }
            ast::Expr::List(ast::ExprList { elts, .. }) => {
                let previously_allowed_paramspec = self
                    .context
                    .inference_flags
                    .replace(InferenceFlags::ALLOW_PARAMSPEC_TYPE_EXPR, false);
                let types = elts
                    .iter()
                    .map(|elt| self.infer_type_expression(elt))
                    .collect::<Vec<_>>();
                self.context.inference_flags.set(
                    InferenceFlags::ALLOW_PARAMSPEC_TYPE_EXPR,
                    previously_allowed_paramspec,
                );
                // N.B. We cannot represent a heterogeneous list of types in our type system, so we
                // use a heterogeneous tuple type to represent the list of types instead.
                let ty = Type::heterogeneous_tuple(db, self.program_environment(), types);
                self.store_expression_type(default_expr, ty);
                if !kind.is_keyword_variadic() {
                    return;
                }
            }
            ast::Expr::Name(_) => {
                let ty = self.infer_type_expression(default_expr);
                if let Some(name) = paramspec_name
                    && self.check_default_for_outer_scope_typevars(ty, default_expr, name)
                {
                    return;
                }
                // another parameter of the same kind: a `ParamSpec` defaults to a `ParamSpec`, as
                // PEP 696 has it, and a keyword-variadic pack to a pack. python sees both as a
                // `ParamSpec`, and a pack's default is one there too
                let same_kind = match ty {
                    Type::TypeVar(typevar) if kind.is_keyword_variadic() => {
                        typevar.is_keyword_variadic(db)
                    }
                    Type::TypeVar(typevar) => typevar.is_paramspec(db),
                    Type::KnownInstance(known_instance) => {
                        !kind.is_keyword_variadic()
                            && known_instance.class(db) == KnownClass::ParamSpec
                    }
                    _ => false,
                };
                // a name that resolves to nothing is already reported as unresolved. a `ParamSpec`
                // default keeps the second report upstream makes for it
                if same_kind || (kind.is_keyword_variadic() && ty.is_unknown()) {
                    return;
                }
            }
            _ => {}
        }
        if kind.is_keyword_variadic() {
            if let Some(builder) = self
                .context
                .report_lint(&INVALID_TYPE_VARIABLE_DEFAULT, default_expr)
            {
                builder.into_diagnostic(
                    "The default of a keyword-variadic pack must name another pack",
                );
            }
        } else if let Some(builder) = self.context.report_lint(&INVALID_PARAMSPEC, default_expr) {
            builder.into_diagnostic(
                "The default value to `ParamSpec` must be either \
                    a list of types, `ParamSpec`, or `...`",
            );
        }
    }

    pub(super) fn infer_typevartuple_definition(
        &mut self,
        node: &ast::TypeParamTypeVarTuple,
        definition: Definition<'db>,
    ) {
        let ast::TypeParamTypeVarTuple {
            range: _,
            node_index: _,
            name,
            bound,
            default,
            is_reified: _,
        } = node;

        let db = self.db();

        if bound.is_some() || default.is_some() {
            self.deferred.insert(definition);
        }
        let identity = TypeVarIdentity::new(
            db,
            &name.id,
            Some(definition),
            TypeVarKind::Pep695TypeVarTuple,
        );
        // basedpython: `*Ts: int` bounds every element of the pack, so the bound is stored on
        // the pack's own typevar and checked element-wise where the pack is specialized
        let ty = Type::KnownInstance(KnownInstanceType::TypeVar(TypeVarInstance::new(
            db,
            identity,
            bound
                .as_deref()
                .map(|_| TypeVarBoundOrConstraintsEvaluation::LazyUpperBound),
            None, // _lower_bound
            None, // explicit_variance
            default.as_deref().map(|_| TypeVarDefaultEvaluation::Lazy),
        )));
        self.add_declaration_with_binding(
            node.into(),
            definition,
            &DeclaredAndInferredType::are_the_same_type(ty),
        );
    }

    /// basedpython: a name captured by a match type's `case` pattern is a type variable.
    ///
    /// The case body is inferred once, in terms of these variables; matching a subject
    /// against the pattern then produces the specialization that substitutes them. A starred
    /// capture (`*Rest`) stands for a whole pack, so it is a `TypeVarTuple`.
    pub(super) fn infer_type_match_capture_definition(
        &mut self,
        name: &ast::Identifier,
        is_variadic: bool,
        definition: Definition<'db>,
    ) {
        let db = self.db();
        let kind = if is_variadic {
            TypeVarKind::Pep695TypeVarTuple
        } else {
            TypeVarKind::Pep695TypeVar
        };
        let ty = Type::KnownInstance(KnownInstanceType::TypeVar(TypeVarInstance::new(
            db,
            TypeVarIdentity::new(db, &name.id, Some(definition), kind),
            None, // _bound_or_constraints
            None, // _lower_bound
            None, // explicit_variance
            None, // _default
        )));
        self.add_declaration_with_binding(
            name.into(),
            definition,
            &DeclaredAndInferredType::are_the_same_type(ty),
        );
    }

    pub(super) fn infer_typevartuple_deferred(&mut self, node: &ast::TypeParamTypeVarTuple) {
        let ast::TypeParamTypeVarTuple {
            range: _,
            node_index: _,
            name,
            bound,
            default,
            is_reified: _,
        } = node;
        let previous_deferred_state =
            self.replace_deferred_state(DeferredExpressionState::Deferred);
        // basedpython: `*Ts: int` / `*Ts: *(int, str)` — evaluated here so that `lazy_bound`
        // can read it back
        if let Some(bound) = bound.as_deref() {
            let _ = self.infer_pack_bound(bound);
        }
        if let Some(default) = default.as_deref() {
            self.infer_typevartuple_default(default, Some(&name.id));
        }
        self.deferred_state = previous_deferred_state;
    }

    pub(super) fn infer_typevartuple_default(
        &mut self,
        default_expr: &ast::Expr,
        typevartuple_name: Option<&str>,
    ) {
        let previously_in_valid_unpack_context = self
            .context
            .inference_flags
            .replace(InferenceFlags::IN_VALID_UNPACK_CONTEXT, true);
        let default_ty = self.infer_type_expression(default_expr);
        self.context.inference_flags.set(
            InferenceFlags::IN_VALID_UNPACK_CONTEXT,
            previously_in_valid_unpack_context,
        );

        if let Some(name) = typevartuple_name
            && self.check_default_for_outer_scope_typevars(default_ty, default_expr, name)
        {
            return;
        }

        if !self
            .type_expression_flags(default_expr)
            .contains(TypeExpressionFlags::UNPACK)
            && !matches!(
                default_ty,
                Type::TypeVar(typevar) if typevar.is_typevartuple(self.db())
            )
            && let Some(builder) = self
                .context
                .report_lint(&INVALID_LEGACY_TYPE_VARIABLE, default_expr)
        {
            builder.into_diagnostic(
                "The default value for `TypeVarTuple` must be an unpacked tuple type \
                    or another TypeVarTuple",
            );
        }
    }

    pub(super) fn infer_legacy_typevartuple(
        &mut self,
        target: &ast::Expr,
        call_expr: &ast::ExprCall,
        definition: Definition<'db>,
        known_class: KnownClass,
    ) -> Type<'db> {
        fn error<'db>(
            context: &InferContext<'db, '_>,
            message: impl std::fmt::Display,
            node: impl Ranged,
        ) -> Type<'db> {
            let db = context.db();
            if let Some(builder) = context.report_lint(&INVALID_LEGACY_TYPE_VARIABLE, node) {
                builder.into_diagnostic(message);
            }
            KnownClass::TypeVarTuple.to_instance(db, context.program_environment())
        }

        let env = self.program_environment();
        let db = self.db();
        let arguments = &call_expr.arguments;
        let is_typing_extensions = known_class == KnownClass::ExtensionsTypeVarTuple;
        let assume_all_features = self.in_stub() || is_typing_extensions;

        let mut default = None;
        let mut covariant = false;
        let mut contravariant = false;
        let mut infer_variance = false;
        let mut name_param_ty = None;
        let mut name_param_node = None;

        if arguments.args.len() > 1 {
            return error(
                &self.context,
                "`TypeVarTuple` can only have one positional argument",
                call_expr,
            );
        }

        if let Some(starred) = arguments.args.iter().find(|arg| arg.is_starred_expr()) {
            return error(
                &self.context,
                "Starred arguments are not supported in `TypeVarTuple` creation",
                starred,
            );
        }

        for kwarg in &arguments.keywords {
            let Some(identifier) = kwarg.arg.as_ref() else {
                return error(
                    &self.context,
                    "Starred arguments are not supported in `TypeVarTuple` creation",
                    kwarg,
                );
            };
            match identifier.id().as_str() {
                "name" => {
                    if !arguments.args.is_empty() {
                        return error(
                            &self.context,
                            "The `name` parameter of `TypeVarTuple` can only be provided once",
                            kwarg,
                        );
                    }
                    name_param_node = Some(&kwarg.value);
                    name_param_ty =
                        Some(self.infer_expression(&kwarg.value, TypeContext::default()));
                }
                "default" => {
                    if !assume_all_features
                        && self.program_environment().python_version(db) < PythonVersion::PY313
                    {
                        error(
                            &self.context,
                            "The `default` parameter of `typing.TypeVarTuple` was added in Python 3.13",
                            kwarg,
                        );
                    }
                    default = Some(TypeVarDefaultEvaluation::Lazy);
                }
                "bound" => {
                    if !assume_all_features
                        && self.program_environment().python_version(db) < PythonVersion::PY315
                    {
                        return error(
                            &self.context,
                            "The `bound` parameter of `typing.TypeVarTuple` was added in Python 3.15",
                            kwarg,
                        );
                    }
                    return error(
                        &self.context,
                        "The `bound` argument for `TypeVarTuple` is not supported",
                        call_expr,
                    );
                }
                "covariant" => {
                    if !assume_all_features
                        && self.program_environment().python_version(db) < PythonVersion::PY315
                    {
                        error(
                            &self.context,
                            "The `covariant` parameter of `typing.TypeVarTuple` was added in Python 3.15",
                            kwarg,
                        );
                    }
                    match self
                        .infer_expression(&kwarg.value, TypeContext::default())
                        .bool(db, env)
                    {
                        Truthiness::AlwaysTrue => covariant = true,
                        Truthiness::AlwaysFalse => {}
                        Truthiness::Uninhabited => return Type::Never,
                        Truthiness::Ambiguous => {
                            return error(
                                &self.context,
                                "The `covariant` parameter of `TypeVarTuple` \
                                cannot have an ambiguous truthiness",
                                &kwarg.value,
                            );
                        }
                    }
                }
                "contravariant" => {
                    if !assume_all_features
                        && self.program_environment().python_version(db) < PythonVersion::PY315
                    {
                        error(
                            &self.context,
                            "The `contravariant` parameter of `typing.TypeVarTuple` was added in Python 3.15",
                            kwarg,
                        );
                    }
                    match self
                        .infer_expression(&kwarg.value, TypeContext::default())
                        .bool(db, env)
                    {
                        Truthiness::AlwaysTrue => contravariant = true,
                        Truthiness::AlwaysFalse => {}
                        Truthiness::Uninhabited => return Type::Never,
                        Truthiness::Ambiguous => {
                            return error(
                                &self.context,
                                "The `contravariant` parameter of `TypeVarTuple` \
                                cannot have an ambiguous truthiness",
                                &kwarg.value,
                            );
                        }
                    }
                }
                "infer_variance" => {
                    if !assume_all_features
                        && self.program_environment().python_version(db) < PythonVersion::PY315
                    {
                        error(
                            &self.context,
                            "The `infer_variance` parameter of `typing.TypeVarTuple` was added in Python 3.15",
                            kwarg,
                        );
                    }
                    match self
                        .infer_expression(&kwarg.value, TypeContext::default())
                        .bool(db, env)
                    {
                        Truthiness::AlwaysTrue => infer_variance = true,
                        Truthiness::AlwaysFalse => {}
                        Truthiness::Uninhabited => return Type::Never,
                        Truthiness::Ambiguous => {
                            return error(
                                &self.context,
                                "The `infer_variance` parameter of `TypeVarTuple` \
                                cannot have an ambiguous truthiness",
                                &kwarg.value,
                            );
                        }
                    }
                }
                name => {
                    error(
                        &self.context,
                        format_args!(
                            "Unknown keyword argument `{name}` in `TypeVarTuple` creation"
                        ),
                        kwarg,
                    );
                    self.infer_expression(&kwarg.value, TypeContext::default());
                }
            }
        }

        let variance = match (covariant, contravariant, infer_variance) {
            (true, true, _) => {
                return error(
                    &self.context,
                    "A `TypeVarTuple` cannot be both covariant and contravariant",
                    call_expr,
                );
            }
            (true, false, true) | (false, true, true) => {
                return error(
                    &self.context,
                    "A `TypeVarTuple` cannot specify variance when `infer_variance=True`",
                    call_expr,
                );
            }
            (true, false, false) => Some(TypeVarVariance::Covariant),
            (false, true, false) => Some(TypeVarVariance::Contravariant),
            (false, false, false) => Some(TypeVarVariance::Invariant),
            (false, false, true) => None,
        };

        let Some(name_param_ty) = name_param_ty.or_else(|| {
            arguments
                .find_positional(0)
                .map(|arg| self.infer_expression(arg, TypeContext::default()))
        }) else {
            return error(
                &self.context,
                "The `name` parameter of `TypeVarTuple` is required.",
                call_expr,
            );
        };

        let name_param = name_param_ty
            .resolve_string_literal(db)
            .map(|name| name.value(db));
        if name_param.is_none()
            && !name_param_ty.is_assignable_to(db, env, KnownClass::Str.to_instance(db, env))
        {
            return error(
                &self.context,
                "The first argument to `TypeVarTuple` must be a string",
                call_expr,
            );
        }
        let name_param_node = name_param_node.or_else(|| arguments.find_positional(0));

        let ast::Expr::Name(ast::ExprName {
            id: target_name, ..
        }) = target
        else {
            return error(
                &self.context,
                "A `TypeVarTuple` definition must be a simple variable assignment",
                target,
            );
        };

        if name_param != Some(target_name.as_str()) {
            report_mismatched_type_name(
                &self.context,
                &MISMATCHED_TYPEVARTUPLE_NAME,
                name_param_node
                    .map(Ranged::range)
                    .unwrap_or_else(|| call_expr.range()),
                "TypeVarTuple",
                target_name,
                name_param,
                name_param_ty,
            );
        }

        if default.is_some() {
            self.deferred.insert(definition);
        }

        let identity = TypeVarIdentity::new(
            db,
            target_name.clone(),
            Some(definition),
            TypeVarKind::LegacyTypeVarTuple,
        );
        Type::KnownInstance(KnownInstanceType::TypeVar(TypeVarInstance::new(
            db, identity, None, None, variance, default,
        )))
    }

    pub(super) fn infer_legacy_paramspec(
        &mut self,
        target: &ast::Expr,
        call_expr: &ast::ExprCall,
        definition: Definition<'db>,
        known_class: KnownClass,
    ) -> Type<'db> {
        fn error<'db>(
            context: &InferContext<'db, '_>,
            message: impl std::fmt::Display,
            node: impl Ranged,
        ) -> Type<'db> {
            let db = context.db();
            if let Some(builder) = context.report_lint(&INVALID_PARAMSPEC, node) {
                builder.into_diagnostic(message);
            }
            // If the call doesn't create a valid paramspec, we'll emit diagnostics and fall back to
            // just creating a regular instance of `typing.ParamSpec`.
            KnownClass::ParamSpec.to_instance(db, context.program_environment())
        }

        let env = self.program_environment();
        let db = self.db();
        let arguments = &call_expr.arguments;
        let is_typing_extensions = known_class == KnownClass::ExtensionsParamSpec;
        let assume_all_features = self.in_stub() || is_typing_extensions;

        let mut default = None;
        let mut covariant = false;
        let mut contravariant = false;
        let mut infer_variance = false;
        let mut name_param_ty = None;
        let mut name_param_node = None;

        if arguments.args.len() > 1 {
            return error(
                &self.context,
                "`ParamSpec` can only have one positional argument",
                call_expr,
            );
        }

        if let Some(starred) = arguments.args.iter().find(|arg| arg.is_starred_expr()) {
            return error(
                &self.context,
                "Starred arguments are not supported in `ParamSpec` creation",
                starred,
            );
        }

        for kwarg in &arguments.keywords {
            let Some(identifier) = kwarg.arg.as_ref() else {
                return error(
                    &self.context,
                    "Starred arguments are not supported in `ParamSpec` creation",
                    kwarg,
                );
            };
            match identifier.id().as_str() {
                "name" => {
                    // Duplicate keyword argument is a syntax error, so we don't have to check if
                    // `name_param_ty.is_some()` here.
                    if !arguments.args.is_empty() {
                        return error(
                            &self.context,
                            "The `name` parameter of `ParamSpec` can only be provided once",
                            kwarg,
                        );
                    }
                    name_param_node = Some(&kwarg.value);
                    name_param_ty =
                        Some(self.infer_expression(&kwarg.value, TypeContext::default()));
                }
                "bound" => {
                    return error(
                        &self.context,
                        "The `bound` argument for `ParamSpec` is not supported",
                        call_expr,
                    );
                }
                "infer_variance" => {
                    if !assume_all_features
                        && self.program_environment().python_version(db) < PythonVersion::PY312
                    {
                        error(
                            &self.context,
                            "The `infer_variance` parameter of `typing.ParamSpec` was added in Python 3.12",
                            kwarg,
                        );
                    }
                    match self
                        .infer_expression(&kwarg.value, TypeContext::default())
                        .bool(db, env)
                    {
                        Truthiness::AlwaysTrue => infer_variance = true,
                        Truthiness::AlwaysFalse => {}
                        Truthiness::Uninhabited => return Type::Never,
                        Truthiness::Ambiguous => {
                            return error(
                                &self.context,
                                "The `infer_variance` parameter of `ParamSpec` \
                                cannot have an ambiguous truthiness",
                                &kwarg.value,
                            );
                        }
                    }
                }
                "covariant" => {
                    match self
                        .infer_expression(&kwarg.value, TypeContext::default())
                        .bool(db, env)
                    {
                        Truthiness::AlwaysTrue => covariant = true,
                        Truthiness::AlwaysFalse => {}
                        Truthiness::Uninhabited => return Type::Never,
                        Truthiness::Ambiguous => {
                            return error(
                                &self.context,
                                "The `covariant` parameter of `ParamSpec` \
                                cannot have an ambiguous truthiness",
                                &kwarg.value,
                            );
                        }
                    }
                }
                "contravariant" => {
                    match self
                        .infer_expression(&kwarg.value, TypeContext::default())
                        .bool(db, env)
                    {
                        Truthiness::AlwaysTrue => contravariant = true,
                        Truthiness::AlwaysFalse => {}
                        Truthiness::Uninhabited => return Type::Never,
                        Truthiness::Ambiguous => {
                            return error(
                                &self.context,
                                "The `contravariant` parameter of `ParamSpec` \
                                cannot have an ambiguous truthiness",
                                &kwarg.value,
                            );
                        }
                    }
                }
                "default" => {
                    if !assume_all_features
                        && self.program_environment().python_version(db) < PythonVersion::PY313
                    {
                        // We don't return here; this error is informational since this will error
                        // at runtime, but the user's intent is plain, we may as well respect it.
                        error(
                            &self.context,
                            "The `default` parameter of `typing.ParamSpec` was added in Python 3.13",
                            kwarg,
                        );
                    }
                    default = Some(TypeVarDefaultEvaluation::Lazy);
                }
                name => {
                    // We don't return here; this error is informational since this will error
                    // at runtime, but it will likely cause fewer cascading errors if we just
                    // ignore the unknown keyword and still understand as much of the typevar as we
                    // can.
                    error(
                        &self.context,
                        format_args!("Unknown keyword argument `{name}` in `ParamSpec` creation"),
                        kwarg,
                    );
                    self.infer_expression(&kwarg.value, TypeContext::default());
                }
            }
        }

        let variance = match (covariant, contravariant, infer_variance) {
            (true, true, _) => {
                return error(
                    &self.context,
                    "A `ParamSpec` cannot be both covariant and contravariant",
                    call_expr,
                );
            }
            (true, false, true) | (false, true, true) => {
                return error(
                    &self.context,
                    "A `ParamSpec` cannot specify variance when `infer_variance=True`",
                    call_expr,
                );
            }
            (true, false, false) => Some(TypeVarVariance::Covariant),
            (false, true, false) => Some(TypeVarVariance::Contravariant),
            (false, false, false) => Some(TypeVarVariance::Invariant),
            (false, false, true) => None,
        };

        let Some(name_param_ty) = name_param_ty.or_else(|| {
            arguments
                .find_positional(0)
                .map(|arg| self.infer_expression(arg, TypeContext::default()))
        }) else {
            return error(
                &self.context,
                "The `name` parameter of `ParamSpec` is required.",
                call_expr,
            );
        };

        let name_param = name_param_ty
            .resolve_string_literal(db)
            .map(|name| name.value(db));
        if name_param.is_none()
            && !name_param_ty.is_assignable_to(db, env, KnownClass::Str.to_instance(db, env))
        {
            return error(
                &self.context,
                "The first argument to `ParamSpec` must be a string",
                call_expr,
            );
        }
        let name_param_node = name_param_node.or_else(|| arguments.find_positional(0));

        let ast::Expr::Name(ast::ExprName {
            id: target_name, ..
        }) = target
        else {
            return error(
                &self.context,
                "A `ParamSpec` definition must be a simple variable assignment",
                target,
            );
        };

        if name_param != Some(target_name.as_str()) {
            report_mismatched_type_name(
                &self.context,
                &MISMATCHED_PARAMSPEC_NAME,
                name_param_node
                    .map(Ranged::range)
                    .unwrap_or_else(|| call_expr.range()),
                "ParamSpec",
                target_name,
                name_param,
                name_param_ty,
            );
        }

        if default.is_some() {
            self.deferred.insert(definition);
        }

        let identity = TypeVarIdentity::new(
            db,
            target_name,
            Some(definition),
            TypeVarKind::LegacyParamSpec,
        );
        Type::KnownInstance(KnownInstanceType::TypeVar(TypeVarInstance::new(
            db, identity, None, None, variance, default,
        )))
    }

    pub(super) fn infer_legacy_typevar(
        &mut self,
        target: &ast::Expr,
        call_expr: &ast::ExprCall,
        definition: Definition<'db>,
        known_class: KnownClass,
    ) -> Type<'db> {
        fn error<'db>(
            context: &InferContext<'db, '_>,
            message: impl std::fmt::Display,
            node: impl Ranged,
        ) -> Type<'db> {
            let db = context.db();
            if let Some(builder) = context.report_lint(&INVALID_LEGACY_TYPE_VARIABLE, node) {
                builder.into_diagnostic(message);
            }
            // If the call doesn't create a valid typevar, we'll emit diagnostics and fall back to
            // just creating a regular instance of `typing.TypeVar`.
            KnownClass::TypeVar.to_instance(db, context.program_environment())
        }

        let env = self.program_environment();
        let db = self.db();
        let arguments = &call_expr.arguments;
        let is_typing_extensions = known_class == KnownClass::ExtensionsTypeVar;
        let assume_all_features = self.in_stub() || is_typing_extensions;

        let mut has_bound = false;
        let mut default = None;
        let mut covariant = false;
        let mut contravariant = false;
        let mut infer_variance = false;
        let mut name_param_ty = None;
        let mut name_param_node = None;

        if let Some(starred) = arguments.args.iter().find(|arg| arg.is_starred_expr()) {
            return error(
                &self.context,
                "Starred arguments are not supported in `TypeVar` creation",
                starred,
            );
        }

        for kwarg in &arguments.keywords {
            let Some(identifier) = kwarg.arg.as_ref() else {
                return error(
                    &self.context,
                    "Starred arguments are not supported in `TypeVar` creation",
                    kwarg,
                );
            };
            match identifier.id().as_str() {
                "name" => {
                    // Duplicate keyword argument is a syntax error, so we don't have to check if
                    // `name_param_ty.is_some()` here.
                    if !arguments.args.is_empty() {
                        return error(
                            &self.context,
                            "The `name` parameter of `TypeVar` can only be provided once.",
                            kwarg,
                        );
                    }
                    name_param_node = Some(&kwarg.value);
                    name_param_ty =
                        Some(self.infer_expression(&kwarg.value, TypeContext::default()));
                }
                "bound" => has_bound = true,
                "covariant" => {
                    match self
                        .infer_expression(&kwarg.value, TypeContext::default())
                        .bool(db, env)
                    {
                        Truthiness::AlwaysTrue => covariant = true,
                        Truthiness::AlwaysFalse => {}
                        Truthiness::Uninhabited => return Type::Never,
                        Truthiness::Ambiguous => {
                            return error(
                                &self.context,
                                "The `covariant` parameter of `TypeVar` \
                                cannot have an ambiguous truthiness",
                                &kwarg.value,
                            );
                        }
                    }
                }
                "contravariant" => {
                    match self
                        .infer_expression(&kwarg.value, TypeContext::default())
                        .bool(db, env)
                    {
                        Truthiness::AlwaysTrue => contravariant = true,
                        Truthiness::AlwaysFalse => {}
                        Truthiness::Uninhabited => return Type::Never,
                        Truthiness::Ambiguous => {
                            return error(
                                &self.context,
                                "The `contravariant` parameter of `TypeVar` \
                                cannot have an ambiguous truthiness",
                                &kwarg.value,
                            );
                        }
                    }
                }
                "default" => {
                    if !assume_all_features
                        && self.program_environment().python_version(db) < PythonVersion::PY313
                    {
                        // We don't return here; this error is informational since this will error
                        // at runtime, but the user's intent is plain, we may as well respect it.
                        error(
                            &self.context,
                            "The `default` parameter of `typing.TypeVar` was added in Python 3.13",
                            kwarg,
                        );
                    }

                    default = Some(TypeVarDefaultEvaluation::Lazy);
                }
                "infer_variance" => {
                    if !assume_all_features
                        && self.program_environment().python_version(db) < PythonVersion::PY312
                    {
                        // We don't return here; this error is informational since this will error
                        // at runtime, but the user's intent is plain, we may as well respect it.
                        error(
                            &self.context,
                            "The `infer_variance` parameter of `typing.TypeVar` was added in Python 3.12",
                            kwarg,
                        );
                    }
                    match self
                        .infer_expression(&kwarg.value, TypeContext::default())
                        .bool(db, env)
                    {
                        Truthiness::AlwaysTrue => infer_variance = true,
                        Truthiness::AlwaysFalse => {}
                        Truthiness::Uninhabited => return Type::Never,
                        Truthiness::Ambiguous => {
                            return error(
                                &self.context,
                                "The `infer_variance` parameter of `TypeVar` \
                                cannot have an ambiguous truthiness",
                                &kwarg.value,
                            );
                        }
                    }
                }
                name => {
                    // We don't return here; this error is informational since this will error
                    // at runtime, but it will likely cause fewer cascading errors if we just
                    // ignore the unknown keyword and still understand as much of the typevar as we
                    // can.
                    error(
                        &self.context,
                        format_args!("Unknown keyword argument `{name}` in `TypeVar` creation"),
                        kwarg,
                    );
                    self.infer_expression(&kwarg.value, TypeContext::default());
                }
            }
        }

        let variance = match (covariant, contravariant, infer_variance) {
            (true, true, _) => {
                return error(
                    &self.context,
                    "A `TypeVar` cannot be both covariant and contravariant",
                    call_expr,
                );
            }
            (true, false, true) | (false, true, true) => {
                return error(
                    &self.context,
                    "A `TypeVar` cannot specify variance when `infer_variance=True`",
                    call_expr,
                );
            }
            (true, false, false) => Some(TypeVarVariance::Covariant),
            (false, true, false) => Some(TypeVarVariance::Contravariant),
            (false, false, false) => Some(TypeVarVariance::Invariant),
            (false, false, true) => None,
        };

        let Some(name_param_ty) = name_param_ty.or_else(|| {
            arguments
                .find_positional(0)
                .map(|arg| self.infer_expression(arg, TypeContext::default()))
        }) else {
            return error(
                &self.context,
                "The `name` parameter of `TypeVar` is required.",
                call_expr,
            );
        };

        let name_param = name_param_ty
            .resolve_string_literal(db)
            .map(|name| name.value(db));
        if name_param.is_none()
            && !name_param_ty.is_assignable_to(db, env, KnownClass::Str.to_instance(db, env))
        {
            return error(
                &self.context,
                "The first argument to `TypeVar` must be a string",
                call_expr,
            );
        }
        let name_param_node = name_param_node.or_else(|| arguments.find_positional(0));

        let ast::Expr::Name(ast::ExprName {
            id: target_name, ..
        }) = target
        else {
            return error(
                &self.context,
                "A `TypeVar` definition must be a simple variable assignment",
                target,
            );
        };

        if name_param != Some(target_name.as_str()) {
            report_mismatched_type_name(
                &self.context,
                &MISMATCHED_TYPEVAR_NAME,
                name_param_node
                    .map(Ranged::range)
                    .unwrap_or_else(|| call_expr.range()),
                "TypeVar",
                target_name,
                name_param,
                name_param_ty,
            );
        }
        let previous_definition_in = |scope, place, before| {
            let use_def = self.index.use_def_map(scope);
            use_def
                .reachable_bindings(place)
                .map(|binding| {
                    (
                        binding.binding_order,
                        binding.binding,
                        binding.reachability_constraint,
                    )
                })
                .chain(use_def.reachable_declarations(place).map(|declaration| {
                    (
                        declaration.declaration_order,
                        declaration.declaration,
                        declaration.reachability_constraint,
                    )
                }))
                .filter(|(order, _, _)| *order < before)
                .filter(|(_, _, reachability)| {
                    evaluate_reachability_with_cache(
                        db,
                        self.program_environment(),
                        Some(self.reachability_cache()),
                        use_def.reachability_constraints(),
                        use_def.predicates(),
                        *reachability,
                    )
                    .may_be_true()
                })
                .filter_map(|(order, definition, _)| {
                    definition
                        .definition()
                        .map(|definition| (order, definition))
                })
                .filter(|(_, definition)| definition.kind(db).is_user_visible())
                .max_by_key(|(order, _)| *order)
                .map(|(_, definition)| definition)
        };

        let scope = definition.file_scope(db);
        let place = definition.place(db);
        let use_def = self.index.use_def_map(scope);
        let definition_order = use_def.reachable_bindings(place).find_map(|binding| {
            (binding.binding.definition() == Some(definition)).then_some(binding.binding_order)
        });
        debug_assert!(definition_order.is_some());

        let previous_definition = definition_order
            .and_then(|before| previous_definition_in(scope, place, before))
            .or_else(|| {
                self.forwarded_assignment_owner(scope, place.expect_symbol())
                    .and_then(|(owner_scope, owner_place)| {
                        let owner_use_def = self.index.use_def_map(owner_scope);
                        let before = owner_use_def
                            .reachable_bindings(owner_place.into())
                            .find_map(|binding| {
                                let definition = binding.binding.definition()?;
                                let DefinitionKind::NestedBindings(nested) = definition.kind(db)
                                else {
                                    return None;
                                };
                                nested
                                    .nested_declarations
                                    .iter()
                                    .any(|declaration| declaration.file_scope_id == scope)
                                    .then_some(binding.binding_order)
                            })?;
                        previous_definition_in(owner_scope, owner_place.into(), before)
                    })
            });
        if let Some(previous_definition) = previous_definition
            && let Some(builder) = self
                .context
                .report_lint(&INVALID_LEGACY_TYPE_VARIABLE, target)
        {
            let mut diagnostic = builder.into_diagnostic(format_args!(
                "Cannot redefine `{target_name}` as a type variable"
            ));
            diagnostic.annotate(
                self.context
                    .secondary(previous_definition.focus_range(db, self.module()))
                    .message("Previously defined here"),
            );
        }

        // Inference of bounds, constraints, and defaults must be deferred, to avoid cycles. So we
        // only check presence/absence/number here.

        let constraints = arguments.args.get(1..).unwrap_or_default();

        let bound_or_constraints = match (has_bound, constraints) {
            (false, []) => None,
            (true, []) => Some(TypeVarBoundOrConstraintsEvaluation::LazyUpperBound),
            (true, _) => {
                return error(
                    &self.context,
                    "A `TypeVar` cannot have both a bound and constraints",
                    call_expr,
                );
            }
            (false, [constraint]) => {
                if let Some(builder) = self
                    .context
                    .report_lint(&INVALID_TYPE_VARIABLE_CONSTRAINTS, constraint)
                {
                    builder.into_diagnostic("A `TypeVar` cannot have exactly one constraint");
                }
                return KnownClass::TypeVar.to_instance(db, env);
            }
            (false, _) => Some(TypeVarBoundOrConstraintsEvaluation::LazyConstraints),
        };

        if bound_or_constraints.is_some() || default.is_some() {
            self.deferred.insert(definition);
        }

        let identity = TypeVarIdentity::new(
            db,
            target_name,
            Some(definition),
            TypeVarKind::LegacyTypeVar,
        );
        Type::KnownInstance(KnownInstanceType::TypeVar(TypeVarInstance::new(
            db,
            identity,
            bound_or_constraints,
            None, // _lower_bound
            variance,
            default,
        )))
    }
}
