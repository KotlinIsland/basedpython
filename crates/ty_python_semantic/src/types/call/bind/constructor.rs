use super::{
    Binding, BindingError, Bindings, CallableBinding, CallableItem, CheckTypesMode,
    generic_context_has_parameter_pack,
};
use smallvec::SmallVec;

use crate::Db;
use crate::ProgramEnvironment;
use crate::types::call::arguments::CallArguments;
use crate::types::constraints::ConstraintSetBuilder;
use crate::types::dedicated::django;
use crate::types::generics::{GenericContext, Specialization};
use crate::types::signatures::Parameter;
use crate::types::typevar::{TypeVarFreshening, TypeVarNonceGenerator};
use crate::types::visitor::any_over_type;
use crate::types::{
    ApplyTypeMappingVisitor, BoundTypeVarInstance, CallableType, ClassLiteral, DynamicType, Type,
    TypeContext, TypeMapping, UnionType, UnsafeUnionType,
};

impl<'db> CallableBinding<'db> {
    pub(crate) fn typing_self_type(&self, db: &'db dyn Db) -> Option<Type<'db>> {
        self.bound_type.map(|bound_type| match self.signature_type {
            Type::BoundMethod(method) => method.typing_self_type(db),
            _ => bound_type,
        })
    }

    pub(crate) fn bind_unused_self(
        &mut self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        self_type: Type<'db>,
    ) {
        for overload in &mut self.overloads {
            if let Some(signature) = overload.signature.bind_unused_self(db, env, self_type) {
                overload.signature = signature;
                overload.return_ty = overload.initial_return_type(db);
            }
        }
    }
}

/// Bindings for a constructor call.
///
/// The `entry` is the first-called constructor method (could be a metaclass `__call__`, a
/// `__new__`, or an `__init__`, depending what is present on the constructed class). Its
/// `downstream_constructor` may link to the next downstream constructor, if present (e.g.
/// metaclass `__call__` could have `__new__` or `__init__` as downstream; `__new__` could have
/// `__init__` as downstream; `__init__` cannot have a downstream). The downstream constructor is
/// only checked if the upstream returns an instance of the class being constructed. (A downstream
/// constructor may itself have a downstream constructor, in the case where metaclass `__call__`,
/// `__new__`, and `__init__` are all present.)
#[derive(Debug, Clone, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct ConstructorBinding<'db> {
    /// The `CallableBinding` for this individual constructor method.
    pub(super) entry: CallableBinding<'db>,
    /// Context for the constructor callable: the instance type being constructed and the kind of
    /// constructor method.
    pub(super) constructor_context: ConstructorContext<'db>,
    /// The next downstream constructor method, if any, to be (conditionally) checked after this
    /// one.
    pub(super) downstream_constructor: Option<Box<Bindings<'db>>>,
    /// whether the call solves the constructed class's own type parameters, as `C(1)` does. in
    /// `C[list[T]]()` the arguments are fixed, and a `T` in them is the caller's even inside `C`,
    /// where it is the same type parameter, so nothing may be substituted into them
    pub(super) solves_class_parameters: bool,
}

/// The constructor methods of a class, reduced by `functools.partial`.
struct ReducedMethods<'db> {
    callables: SmallVec<[CallableType<'db>; 1]>,
    /// Whether the methods say anything about the type parameters of the class.
    mention_class_parameters: bool,
}

impl<'db> ReducedMethods<'db> {
    /// Combines the methods of `self` and `other`, all of which the same call is passed to.
    ///
    /// A call solves the type parameters of the class from all of its methods together, which
    /// callables checked one by one can't express. So when one side mentions them, the other has to
    /// add nothing to it, and is left out.
    fn merge(
        mut self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        other: Self,
    ) -> Option<Self> {
        match (
            self.mention_class_parameters,
            other.mention_class_parameters,
        ) {
            (false, false) => {
                self.callables.extend(other.callables);
                Some(self)
            }
            (false, true) => self.accepts_calls_of(db, env, &other).then_some(other),
            (true, false) => other.accepts_calls_of(db, env, &self).then_some(self),
            (true, true) => None,
        }
    }

    /// Whether every call that `other` accepts is one `self` accepts too, as
    /// `__new__(cls, *args: Any, **kwargs: Any)` does beside any `__init__`.
    fn accepts_calls_of(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        other: &Self,
    ) -> bool {
        // a parameter annotated with `Any` takes every argument
        let accepting = |callable: &CallableType<'db>, return_ty: Type<'db>| {
            Type::Callable(callable.with_return_type(db, return_ty)).bottom_materialization(db, env)
        };
        self.callables.iter().all(|own| {
            other.callables.iter().any(|others| {
                accepting(own, Type::Never).is_redundant_with(
                    db,
                    env,
                    accepting(others, Type::object()),
                )
            })
        })
    }
}

impl<'db> ConstructorBinding<'db> {
    pub(super) fn new(
        entry: CallableBinding<'db>,
        constructor_context: ConstructorContext<'db>,
    ) -> Self {
        Self {
            entry,
            constructor_context,
            downstream_constructor: None,
            solves_class_parameters: false,
        }
    }

    pub(super) fn context(&self) -> ConstructorContext<'db> {
        self.constructor_context
    }

    pub(super) fn constructed_instance_type(&self) -> Type<'db> {
        self.constructor_context.instance_type()
    }

    pub(super) fn callable(&self) -> &CallableBinding<'db> {
        &self.entry
    }

    pub(super) fn callable_mut(&mut self) -> &mut CallableBinding<'db> {
        &mut self.entry
    }

    pub(super) fn set_constructed_instance_type(&mut self, instance_type: Type<'db>) {
        self.constructor_context = self.constructor_context.with_instance_type(instance_type);
    }

    pub(super) fn set_downstream_constructor(&mut self, bindings: Bindings<'db>) {
        self.downstream_constructor = Some(Box::new(bindings));
    }

    pub(super) fn freshen_generic_contexts_in_place(
        &mut self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        nonce_generator: &TypeVarNonceGenerator<'db>,
    ) {
        if !self.solves_class_parameters {
            self.entry
                .freshen_generic_contexts_in_place(db, env, nonce_generator);
            if let Some(downstream) = self.downstream_constructor_mut() {
                downstream.freshen_generic_contexts_in_place(db, env, nonce_generator);
            }
            return;
        }
        let instance_type = self.constructed_instance_type();
        let Some((_, specialization)) = instance_type.class_specialization(db, env) else {
            return;
        };
        let generic_context = specialization.generic_context(db);
        if generic_context_has_parameter_pack(db, generic_context)
            || !nonce_generator.should_freshen(db, generic_context)
        {
            return;
        }

        let delta = nonce_generator.next().value();
        let type_mapping = TypeMapping::FreshenBoundTypeVars {
            generic_context,
            freshening: TypeVarFreshening::Offset(delta),
        };
        let fresh_instance_type =
            instance_type.apply_type_mapping(db, env, &type_mapping, TypeContext::default());
        if fresh_instance_type == instance_type {
            return;
        }
        self.freshen_class_typevars(db, env, generic_context, delta, fresh_instance_type);
    }

    fn freshen_class_typevars(
        &mut self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        generic_context: GenericContext<'db>,
        delta: u32,
        fresh_instance_type: Type<'db>,
    ) {
        let type_mapping = TypeMapping::FreshenBoundTypeVars {
            generic_context,
            freshening: TypeVarFreshening::Offset(delta),
        };

        // Keep the source-level instance on `ConstructorBinding`; the final return type applies
        // the inferred specialization to that instance. Only the per-overload context is
        // call-local, so its instance must use the same fresh type variables as the signature.
        let constructor_context = self.context().with_instance_type(fresh_instance_type);
        let visitor = ApplyTypeMappingVisitor::new(env);
        self.entry.bound_type = self.entry.bound_type.map(|bound_type| {
            bound_type.apply_type_mapping_impl(
                db,
                env,
                &type_mapping,
                TypeContext::default(),
                &visitor,
            )
        });
        for overload in &mut self.entry.overloads {
            // The constructor's `Self` bound must use the same fresh class type variables as
            // its receiver. Include only `Self` variables owned by this signature, so a caller's
            // `Self` used as an explicit class type argument retains its original bound.
            let signature_context = GenericContext::from_typevar_instances(
                db,
                env,
                generic_context.variables(db).chain(
                    overload
                        .signature
                        .generic_context
                        .into_iter()
                        .flat_map(|context| context.variables(db))
                        .filter(|typevar| typevar.typevar(db).is_self(db)),
                ),
            );
            overload.signature = overload.signature.apply_type_mapping_impl(
                db,
                &TypeMapping::FreshenBoundTypeVars {
                    generic_context: signature_context,
                    freshening: TypeVarFreshening::Offset(delta),
                },
                TypeContext::default(),
                &ApplyTypeMappingVisitor::new(env),
            );
            overload.set_constructor_context(db, constructor_context);
        }

        if let Some(downstream) = self.downstream_constructor_mut() {
            for downstream_binding in downstream
                .iter_callable_items_mut()
                .filter_map(CallableItem::as_constructor_mut)
            {
                downstream_binding.freshen_class_typevars(
                    db,
                    env,
                    generic_context,
                    delta,
                    fresh_instance_type,
                );
            }
        }
    }

    /// Match parameters for this constructor method and downstream constructors.
    pub(super) fn match_parameters(
        &mut self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        arguments: &CallArguments<'_, 'db>,
    ) {
        self.entry.match_parameters(db, env, arguments);

        // We don't know at this point whether we'll need to check downstream constructors or not
        // (since we can't resolve return types yet), so we match parameters for all downstream
        // constructors; this may be needed for argument type contexts.
        if let Some(downstream) = self.downstream_constructor.as_mut() {
            downstream.match_parameters_in_place(db, env, arguments);
        }
    }

    /// Check types for all bindings in this constructor.
    ///
    /// Provisional checks preserve downstream constructors. Final checks discard inactive ones.
    pub(super) fn check_types(
        &mut self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        constraints: &ConstraintSetBuilder<'db>,
        argument_types: &CallArguments<'_, 'db>,
        call_expression_tcx: TypeContext<'db>,
        mode: CheckTypesMode,
    ) {
        self.entry.check_types(
            db,
            env,
            constraints,
            argument_types,
            call_expression_tcx,
            mode,
        );

        // Now that we've fully checked our own callable, we can determine whether downstream
        // constructors should be checked or not.
        if mode.is_provisional() {
            if let Some(downstream) = self.downstream_constructor_mut() {
                downstream.check_elements(
                    db,
                    env,
                    constraints,
                    argument_types,
                    call_expression_tcx,
                    &[],
                    mode,
                );
            }
        } else if !self.should_check_downstream(db, env) {
            // If not, we can discard the downstream constructor bindings entirely.
            self.downstream_constructor = None;
        }
    }

    /// For constructors which may have downstreams (that is, metaclass `__call__` or `__new__`),
    /// analyze their overloads to determine whether to check downstream constructors.
    ///
    /// We analyze overloads individually rather than just relying on the resolved return type of
    /// the overall callable, because in multiple-matching-overload cases where the overload
    /// resolution algorithm might just collapse to `Unknown`, we want to make a more informed
    /// decision based on whether all overloads return instance types, or not.
    fn should_check_downstream(&self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> bool {
        let constructor_kind = self.constructor_kind();
        if constructor_kind.is_init() || self.downstream_constructor().is_none() {
            return false;
        }

        let callable = self.callable();
        if callable.as_result().is_err() {
            return false;
        }

        callable
            .matching_overloads()
            .any(|(_, overload)| self.overload_continues_downstream(db, env, overload))
    }

    /// Whether a call that selects `overload` goes on to the next constructor method, which it does
    /// when the overload returns the constructed instance type itself, or an instance of the
    /// constructed class.
    fn overload_continues_downstream(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        overload: &Binding<'db>,
    ) -> bool {
        overload.return_ty == self.constructed_instance_type()
            || self
                .constructed_class_literal(db, env)
                .is_some_and(|class_literal| {
                    constructor_returns_instance(db, env, class_literal, overload.return_ty)
                })
    }

    /// Returns the reduced callables of `functools.partial(C, ...)`. a call of the partial has to be
    /// accepted by all of them, as every constructor method is passed the whole call.
    ///
    /// `None` when no signature says what a call of the partial does.
    pub(super) fn functools_partial_callables(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        partial_overload: &mut Binding<'db>,
        bound_call_arguments: &CallArguments<'_, 'db>,
    ) -> Option<SmallVec<[CallableType<'db>; 1]>> {
        self.reduced_methods(db, env, partial_overload, bound_call_arguments)
            .map(|reduced| reduced.callables)
    }

    /// Reduces this constructor method and those after it.
    ///
    /// `None` when they can't be combined, when a method declares another return type than the
    /// constructed instance, or when only some of the overloads the call could still select go on to
    /// the next method.
    fn reduced_methods(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        partial_overload: &mut Binding<'db>,
        bound_call_arguments: &CallArguments<'_, 'db>,
    ) -> Option<ReducedMethods<'db>> {
        let mut callables = self.entry.partially_applied_callables(
            db,
            env,
            partial_overload,
            bound_call_arguments,
        )?;
        // Without a class to say which instance a method makes, as for `type[T]`, every method that
        // returns makes the constructed instance
        if self.constructed_class_literal(db, env).is_none() {
            for callable in &mut callables {
                *callable = callable.with_return_type(db, self.constructed_instance_type());
            }
        }
        let mut reduced = ReducedMethods {
            callables,
            mention_class_parameters: self.entry_mentions_class_parameters(db, env),
        };
        let Some(downstream) = self.downstream_constructor() else {
            return Some(reduced);
        };

        let all_construct_the_instance = self.partial_candidates().all(|overload| {
            self.overload_continues_downstream(db, env, overload)
                && overload.returns_constructed_instance(db)
        });
        if !all_construct_the_instance {
            return None;
        }

        for element in &downstream.elements {
            let [CallableItem::Constructor(constructor)] = element.items.as_slice() else {
                return None;
            };
            let next =
                constructor.reduced_methods(db, env, partial_overload, bound_call_arguments)?;
            reduced = reduced.merge(db, env, next)?;
        }
        Some(reduced)
    }

    /// The overloads of this method that a call of the partial could still select.
    fn partial_candidates(&self) -> impl Iterator<Item = &Binding<'db>> {
        self.entry.overloads().iter().filter(|overload| {
            !overload
                .errors
                .iter()
                .any(BindingError::is_relevant_for_partial_application)
        })
    }

    /// Whether this method says anything about the type parameters of the constructed class that a
    /// call solves, in an annotation of a parameter or of its receiver (`self: C[int]`).
    fn entry_mentions_class_parameters(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> bool {
        if !self.solves_class_parameters {
            return false;
        }
        let receivers = usize::from(self.entry.bound_type.is_some());
        self.partial_candidates().any(|overload| {
            let Some((_, specialization)) = overload
                .constructor_context
                .and_then(|context| context.instance_type().class_specialization(db, env))
            else {
                return false;
            };
            overload
                .signature
                .parameters()
                .iter()
                .enumerate()
                .any(|(index, parameter)| {
                    let annotated = parameter.annotated_type();
                    if index < receivers {
                        // `Self`, whether written or not, is bound to the instance the call makes,
                        // whose type arguments are the parameters themselves
                        return annotated
                            .class_specialization(db, env)
                            .is_some_and(|(_, receiver)| receiver != specialization);
                    }
                    any_over_type(db, env, annotated, false, |ty| {
                        specialization.types(db).contains(&ty)
                    })
                })
        })
    }

    /// Discards an inactive downstream constructor.
    pub(super) fn discard_downstream_constructor(
        &mut self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> bool {
        if self.should_check_downstream(db, env) {
            true
        } else {
            self.downstream_constructor = None;
            false
        }
    }

    pub(super) fn downstream_constructor(&self) -> Option<&Bindings<'db>> {
        self.downstream_constructor.as_deref()
    }

    pub(super) fn downstream_constructor_mut(&mut self) -> Option<&mut Bindings<'db>> {
        self.downstream_constructor.as_deref_mut()
    }

    pub(super) fn init_argument_matches_keyword_variadic(&self, argument_index: usize) -> bool {
        if self.constructor_kind().is_init() {
            self.entry.argument_matches_keyword_variadic(argument_index)
        } else {
            self.downstream_constructor().is_some_and(|downstream| {
                downstream.constructor_init_argument_matches_keyword_variadic(argument_index)
            })
        }
    }

    pub(super) fn map<F>(self, f: &F) -> ConstructorBinding<'db>
    where
        F: Fn(CallableBinding<'db>) -> CallableBinding<'db>,
    {
        // TODO: Model the nested constructor chain if we want to support class objects assigned to
        // `__new__`. For now, map the callable itself and drop its downstream constructor checks
        // instead of panicking.
        ConstructorBinding {
            entry: f(self.entry),
            constructor_context: self.constructor_context,
            downstream_constructor: None,
            solves_class_parameters: self.solves_class_parameters,
        }
    }

    /// Compute the overall effective return type of this `ConstructorBinding`.
    pub(super) fn return_type(&self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Type<'db> {
        // If we are checking downstream constructors, and the downstream constructor resolves to a
        // non-instance return, that becomes the effective constructor return. This can only happen
        // if we are a metaclass `__call__` returning an instance of the constructed class, but
        // that class has a downstream `__new__` that does not.
        //
        // TODO: If the metaclass `__call__` return type in this scenario is explicitly annotated
        // with e.g. `-> T` where `cls: type[T]` (not just un-annotated), should this actually be
        // an error? It seems to imply that the metaclass `__call__` is violating its own return
        // annotation. But no other type checker considers it an error, and it probably rarely if
        // ever comes up.)
        if let Some(downstream) = self.downstream_constructor()
            && let Some(constructor_class_literal) = self.constructed_class_literal(db, env)
        {
            let downstream_return = downstream.return_type(db, env);
            if !constructor_returns_instance(db, env, constructor_class_literal, downstream_return)
            {
                return downstream_return;
            }
        }

        // If `__new__` or metaclass `__call__` produced an explicit return type, use it
        // directly rather than building an instance of the constructed class.
        if let Some(return_ty) = self.explicit_return_type(db, env) {
            return return_ty;
        }

        if let Some(pinned) = self.django_field_instance_type(db, env) {
            return pinned;
        }

        self.instance_return_type(db, env)
    }

    /// The type of the constructed instance itself, used when no overload dictates a more
    /// specific return type.
    fn instance_return_type(&self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Type<'db> {
        let instance_type = self.constructed_instance_type();
        if !self.solves_class_parameters {
            return instance_type;
        }
        let holes = GenericContext::of_holes(db, env, instance_type);
        if let Some(specialization) = self.instance_return_specialization(db, env, None) {
            // basedpython: `Box[_](1)` constructs the `Box` that its constructor gives the `_` of
            if let Some(holes) = holes
                && let Some((class, _)) = instance_type.class_specialization(db, env)
            {
                let constructed =
                    Type::instance(db, env, class.apply_specialization(db, |_| specialization));
                let given = holes
                    .fill_holes(db, env, instance_type, constructed)
                    .unwrap_or_else(|| holes.unknown_specialization(db, None));
                return instance_type.apply_specialization(db, given);
            }
            return instance_type.apply_optional_specialization(db, Some(specialization));
        }
        // No overload accepted the arguments and nothing was inferred, so the instance is still
        // carrying the class's own type parameters. They describe the class's declaration, not
        // this call's result, so the reader gets `Unknown` rather than a type variable of a class
        // they never named.
        if self.first_matching_overload().is_none()
            && let Some((_, class_specialization)) = instance_type.class_specialization(db, env)
        {
            return instance_type
                .apply_optional_specialization(db, Some(erase_unsolved(db, class_specialization)));
        }
        instance_type
    }

    /// django field constructors: pin the `_ST`/`_GT` (or m2m `_To`/`_Through`)
    /// specialization that django-stubs leaves to its mypy plugin, where it does (see
    /// `dedicated/django.rs`). restricted to `__init__`-kind bindings because
    /// that is where the `to=`/`null=`/`through=` arguments bind
    fn django_field_instance_type(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<Type<'db>> {
        if !self.constructor_kind().is_init() {
            return None;
        }
        let class = self.constructed_class_literal(db, env)?.as_static()?;
        let overload = self.first_matching_overload()?;
        let keyword = |name: &str| {
            overload
                .parameter_type_by_name(db, name, false)
                .ok()
                .flatten()
        };
        match django::field_constructor_instance_type(
            db,
            env,
            class,
            keyword("to"),
            keyword("null"),
            keyword("through"),
        )? {
            django::FieldInstance::Pinned(ty) => Some(ty),
            django::FieldInstance::Constructed => None,
        }
    }

    fn first_matching_overload(&self) -> Option<&Binding<'db>> {
        self.callable()
            .matching_overloads()
            .map(|(_, overload)| overload)
            .next()
    }

    /// Combine inferred specializations from this constructor and downstream constructors. The
    /// resulting specialization can be applied either to the constructed instance type or to an
    /// explicit `__new__` / `__call__` return annotation that is an instance of the constructed
    /// type or a subclass.
    fn instance_return_specialization(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        explicit_return: Option<&Binding<'db>>,
    ) -> Option<Specialization<'db>> {
        if !self.solves_class_parameters {
            return None;
        }
        let constructed_instance_type = self.constructed_instance_type();
        // This will be `None` if we're constructing a non-generic class. If we're constructing a
        // non-specialized generic class (`C(...)`), it'll be the identity specialization. If we're
        // constructing an already-specialized generic alias (`C[str](...)`), it'll be the
        // specialization of that alias.
        let (class_literal, class_specialization) =
            constructed_instance_type.class_specialization(db, env)?;
        let class_context = class_specialization.generic_context(db);

        let mut combined: Option<Vec<Option<Type<'db>>>> = None;
        let mut combine_binding_types = |binding: &Self, explicit_return: Option<&Binding<'db>>| {
            let matching = explicit_return.or_else(|| binding.first_matching_overload());
            // no overload accepted the arguments, so nothing was inferred for the type
            // parameters the accepted one would have filled in
            let overload_failed = matching.is_none();
            let Some(overload) =
                matching.or_else(|| binding.callable().unambiguous_failing_overload())
            else {
                return;
            };
            // Parameter checking uses defaults for unsolved variables, but those defaults must
            // not compete with types inferred by another constructor method. Project missing
            // class bindings to a marker so we can distinguish them from inferred types, including
            // an inferred `Unknown`. The overload's instance type contains call-local typevars.
            //
            // basedpython: a class type variable the call solves to `Never` (see
            // `call_specialization`) was inferred, not missing, so it is not marked
            let partial_specialization = (|| {
                let (_, class_specialization) = overload
                    .constructor_context?
                    .instance_type()
                    .class_specialization(db, env)?;
                overload.specialization_with_unsolved(db, env, |typevar| {
                    class_specialization
                        .types(db)
                        .contains(&Type::TypeVar(typevar))
                        .then_some(Type::Dynamic(DynamicType::UnspecializedTypeVar))
                })
            })();
            // A marker for the entire class argument means there was no inference. Structural
            // annotations such as `C[list[T]]` still contribute a type; use their resolved form
            // so nested markers do not escape into the constructed instance.
            let inferred_types = |partial: Specialization<'db>, resolved: Specialization<'db>| {
                partial
                    .types(db)
                    .iter()
                    .zip(resolved.types(db))
                    .map(|(partial, resolved)| {
                        (*partial != Type::Dynamic(DynamicType::UnspecializedTypeVar))
                            .then_some(*resolved)
                    })
                    .collect::<Vec<_>>()
            };
            let project_class_arguments =
                |ty: Type<'db>, resolved_ty: Type<'db>| -> Option<Vec<Option<Type<'db>>>> {
                    let partial = ty
                        .apply_optional_specialization(db, partial_specialization)
                        .specialization_of(db, env, class_literal)?;
                    let resolved = resolved_ty.specialization_of(db, env, class_literal)?;
                    Some(inferred_types(partial, resolved))
                };
            let return_types = if explicit_return.is_some() {
                // The caller applies these bindings to the return annotation. Infer them in
                // declaration order so an annotation like `Pair[U, T]` swaps the arguments once.
                let instance = overload
                    .constructor_context
                    .unwrap_or(binding.context())
                    .instance_type();
                project_class_arguments(
                    instance,
                    instance
                        .apply_optional_specialization(db, overload.merged_specialization(db, env)),
                )
            } else {
                project_class_arguments(overload.unspecialized_return_type(db), overload.return_ty)
            };

            // TODO All this handling of return-specialization vs self-specialization is a hacky
            // work-around to a situation that can occur with a case like `def __init__(self:
            // "Class6[V1, V2]", v1: V1, v2: V2)`, where we don't currently solve across the entire
            // call, so the self annotation gives us `V1 = T1`, `V2 = T2` (where `T1` and `T2` are
            // the class typevars), and we consider T1 and T2 as unknowns. This will be fixed when
            // we start building up constraint sets across the full call. We should be able to just
            // use the return specialization and eliminate all this.
            let return_types_are_informative = return_types.as_ref().is_some_and(|types| {
                types
                    .iter()
                    .flatten()
                    .any(|mapped_ty| !mapped_ty.is_unknown())
            });
            let types = if return_types_are_informative {
                return_types
            } else {
                let self_parameter_types = (|| {
                    let self_param_ty = overload.signature.parameters().get(0)?.annotated_type();
                    let resolved_self_param_ty = self_param_ty
                        .apply_optional_specialization(db, overload.merged_specialization(db, env));
                    let mut types = project_class_arguments(self_param_ty, resolved_self_param_ty)?;
                    for mapped_ty in types.iter_mut().flatten() {
                        let without_unknown =
                            mapped_ty.filter_union(db, env, |element| !element.is_unknown());
                        if !without_unknown.is_never() {
                            *mapped_ty = without_unknown;
                        }
                        *mapped_ty = mapped_ty.promote_numbers(db, env, overload.call_numeric());
                    }
                    Some(types)
                })();
                self_parameter_types.or(return_types).or_else(|| {
                    let resolved = overload.merged_specialization(db, env)?;
                    Some(inferred_types(
                        partial_specialization
                            .unwrap_or(resolved)
                            .restrict(db, class_context)?,
                        resolved.restrict(db, class_context)?,
                    ))
                })
            };
            // end TODO

            let Some(mut types) = types else {
                return;
            };
            // A failing overload infers nothing, so any type parameter it still maps to itself was
            // never solved. Leaving it as the type variable would publish a type variable of the
            // callee's own signature to everyone who reads the result, so it counts as missing:
            // another constructor method may still solve it, and otherwise it takes its default,
            // or `Unknown` — the same answer a failed call to an overloaded function gives.
            if overload_failed {
                for (variable, mapped_ty) in class_context.variables(db).zip(types.iter_mut()) {
                    if let Some(Type::TypeVar(mapped)) = *mapped_ty
                        && mapped == variable
                    {
                        *mapped_ty = None;
                    }
                }
            }
            if let Some(previous) = &mut combined {
                for (previous, inferred) in previous.iter_mut().zip(types) {
                    *previous = match (*previous, inferred) {
                        (Some(previous), Some(inferred)) => {
                            Some(UnionType::from_two_elements(db, env, previous, inferred))
                        }
                        (previous, inferred) => previous.or(inferred),
                    };
                }
            } else {
                combined = Some(types);
            }
        };

        combine_binding_types(self, explicit_return);

        if let Some(downstream) = self.downstream_constructor() {
            for downstream_binding in downstream
                .iter_callable_items()
                .filter_map(CallableItem::as_constructor)
            {
                combine_binding_types(downstream_binding, None);
            }
        }

        combined.map(|types| {
            class_context
                .specialize_partial(db, types)
                .apply_optional_specialization(db, Some(class_specialization))
        })
    }

    /// Compute the explicit return type from a `__new__` or metaclass `__call__`.
    ///
    /// This method is only used for `__new__` and metaclass `__call__`, which (unlike `__init__`)
    /// can have explicit return types that determine the result of the constructor call.
    ///
    /// Returning `None` means "no explicit return type override, just construct an instance of the
    /// constructed class; default constructor behavior."
    ///
    /// This must be called only after downstream constructor bindings have been type-checked,
    /// because instance-returning constructor paths may incorporate downstream specializations.
    fn explicit_return_type(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<Type<'db>> {
        if self.constructor_kind().is_init() || self.constructed_class_literal(db, env).is_none() {
            return None;
        }

        let matching_overloads = self
            .callable()
            .matching_overloads()
            .map(|(_, overload)| overload);

        // If we have matching overloads, only those are candidates. If all overloads failed,
        // consider all overloads' return types. (This increases the chances of an `Unknown`
        // return, but still preserves more precise returns in unambiguous cases.)
        if matching_overloads.clone().next().is_none() {
            self.analyze_overload_returns(db, env, self.callable().overloads(), false)
        } else {
            self.analyze_overload_returns(db, env, matching_overloads, true)
        }
    }

    /// Combine return types from an iterator of overloads to determine the effective explicit
    /// return type of the constructor call. See `explicit_return_type` for details.
    ///
    /// `matched` records whether these are the overloads that matched the call. When several of
    /// them disagree, the call could produce any one of their returns, which is exactly an unsafe
    /// union. When no overload matched at all we are recovering from an error instead, so we fall
    /// back to `Unknown` rather than letting a speculative menu cause follow-on diagnostics.
    fn analyze_overload_returns<'a>(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        overloads: impl IntoIterator<Item = &'a Binding<'db>>,
        matched: bool,
    ) -> Option<Type<'db>>
    where
        'db: 'a,
    {
        // If we see multiple instance returns, we return `None` (we know we are constructing an
        // instance of the constructed class, but we don't have more precise information.)
        // Otherwise, we return the single non-instance return if present, or the single
        // instance return we saw (this is different from simply returning `None` since it
        // could be a specific subclass of the constructed class.)
        let mut sole_instance_return = None;
        let mut saw_instance_return = false;
        let mut non_instance_returns: Vec<Type<'db>> = Vec::new();
        for overload in overloads {
            let (return_ty, is_instance_return) = self.single_overload_return(db, env, overload);
            if is_instance_return {
                if saw_instance_return {
                    sole_instance_return = None;
                } else {
                    sole_instance_return = Some(return_ty);
                    saw_instance_return = true;
                }
            } else if !non_instance_returns.contains(&return_ty) {
                non_instance_returns.push(return_ty);
            }
        }

        match non_instance_returns.as_slice() {
            [] => sole_instance_return,
            [sole_non_instance_return] if !saw_instance_return => Some(*sole_non_instance_return),
            _ => {
                if !matched {
                    return Some(Type::unknown());
                }
                if saw_instance_return {
                    non_instance_returns.push(
                        sole_instance_return.unwrap_or_else(|| self.instance_return_type(db, env)),
                    );
                }
                Some(UnsafeUnionType::from_inferred_elements(
                    db,
                    env,
                    non_instance_returns,
                ))
            }
        }
    }

    /// Compute the effective return type for the given constructor overload. This differs from the
    /// ordinary return type in that, if the overload returns an instance type, we apply a broader
    /// specialization derived (possibly) also from downstream constructors.
    ///
    /// Return a tuple of `(return_type, is_instance_return)`.
    fn single_overload_return(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        overload: &Binding<'db>,
    ) -> (Type<'db>, bool) {
        let return_ty = overload
            .unspecialized_return_type(db)
            .apply_optional_specialization(
                db,
                overload
                    .merged_specialization(db, env)
                    .map(|specialization| {
                        Self::unspecialize_class_type_variables(db, env, overload, specialization)
                    }),
            );
        if self
            .constructed_class_literal(db, env)
            .is_some_and(|class_literal| {
                constructor_returns_instance(db, env, class_literal, return_ty)
            })
        {
            return (
                return_ty.apply_optional_specialization(
                    db,
                    self.instance_return_specialization(db, env, Some(overload)),
                ),
                true,
            );
        }

        (overload.return_ty, false)
    }

    /// "Un-specialize" class-level type variables in an overload specialization.
    ///
    /// Per-overload specialization may contain defaulted (typically `Unknown`) solutions for the
    /// constructed class's own type variables. That is fine for parameter checking, but when
    /// inferring a type for a constructed instance, we need to also consider other sources of
    /// specialization, such as downstream constructors, but we lose the class type variables
    /// before the constructor-wide specialization can refine them. To avoid that, this helper
    /// maps the call's class type variables back to their declaration occurrences, where the
    /// constructor-wide specialization can replace them, while preserving specializations of
    /// method-level type parameters.
    ///
    /// TODO: This could be made simpler if we more clearly marked unsolved typevars in a
    /// specialization; we could probably avoid this entirely and just combine the specializations.
    fn unspecialize_class_type_variables(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        overload: &Binding<'db>,
        specialization: Specialization<'db>,
    ) -> Specialization<'db> {
        let Some((_, class_specialization)) = overload
            .constructor_context
            .and_then(|context| context.instance_type().class_specialization(db, env))
        else {
            return specialization;
        };

        let types: Box<[_]> = specialization
            .types(db)
            .iter()
            .copied()
            .zip(specialization.generic_context(db).variables(db))
            .map(|(mapped_ty, typevar)| {
                class_specialization
                    .types(db)
                    .iter()
                    .zip(class_specialization.generic_context(db).variables(db))
                    .find_map(|(argument, parameter)| {
                        (argument.as_typevar()?.identity(db) == typevar.identity(db))
                            .then_some(Type::TypeVar(parameter))
                    })
                    .unwrap_or(mapped_ty)
            })
            .collect();

        Specialization::new(
            db,
            specialization.generic_context(db),
            types,
            specialization.materialization_kind(db),
            None,
            specialization.projections(db).to_vec().into_boxed_slice(),
        )
    }

    pub(super) fn constructed_class_literal(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<ClassLiteral<'db>> {
        let instance_type = self.constructed_instance_type();
        let lookup_instance = match instance_type {
            Type::Intersection(_) => instance_type.flatten_typevars(db, env),
            _ => instance_type,
        };
        lookup_instance
            .as_nominal_instance()
            // TODO may need to handle `Type::KnownInstance` here as well?
            .map(|instance| instance.class(db, env).class_literal(db))
    }

    fn constructor_kind(&self) -> ConstructorCallableKind {
        self.constructor_context.kind()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct ConstructorContext<'db> {
    instance_type: Type<'db>,
    kind: ConstructorCallableKind,
}

impl<'db> ConstructorContext<'db> {
    pub(super) fn new(instance_type: Type<'db>, kind: ConstructorCallableKind) -> Self {
        Self {
            instance_type,
            kind,
        }
    }

    fn with_instance_type(self, instance_type: Type<'db>) -> Self {
        Self {
            instance_type,
            ..self
        }
    }

    fn instance_type(self) -> Type<'db> {
        self.instance_type
    }

    pub(super) fn kind(self) -> ConstructorCallableKind {
        self.kind
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, get_size2::GetSize)]
pub(crate) enum ConstructorCallableKind {
    /// A metaclass `__call__` method.
    MetaclassCall,
    /// A `__new__` constructor.
    New,
    /// An `__init__` method.
    Init,
}

impl ConstructorCallableKind {
    fn is_init(self) -> bool {
        matches!(self, ConstructorCallableKind::Init)
    }
}

/// Classify a return type as either being an instance of the given `class_literal` or not, for
/// purposes of deciding whether downstream constructors should be checked. Some cases are obvious,
/// some are judgment calls (and we follow the judgment of the typing spec). For example, an
/// explicit `Any` is considered "not an instance", but an `Unknown` is considered "an instance".
fn constructor_returns_instance<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class_literal: ClassLiteral<'db>,
    return_ty: Type<'db>,
) -> bool {
    match return_ty.resolve_type_alias(db) {
        Type::Union(union) => union
            .elements(db)
            .iter()
            .all(|element| constructor_returns_instance(db, env, class_literal, *element)),
        Type::Intersection(intersection) => intersection
            .iter_positive(db)
            .any(|element| constructor_returns_instance(db, env, class_literal, element)),
        // Spec says an explicit `Any` return type should be considered non-instance.
        Type::Dynamic(DynamicType::Any) => false,
        // But a missing return annotation should be considered instance.
        // TODO currently this is also true for explicit annotations that resolve to `Unknown`;
        // should it be? Other type checkers also treat it this way.
        Type::Dynamic(_) => true,
        // A `Never` constructor return is terminal and does not run downstream construction.
        Type::Never => false,
        Type::NominalInstance(instance) => instance
            .class(db, env)
            .is_subtype_of_class_literal(db, class_literal),
        // We don't need to handle `ProtocolInstance` here, since the only way a protocol can be
        // instantiated is if a nominal class inherits it. If the nominal class inherits a
        // `__new__` from the protocol, either that `__new__` will return `Self` or equivalent,
        // in which case we'll already solve it to the subclass and consider it an instance
        // type, or it will return an explicit annotation of the protocol type itself, in which
        // case we shouldn't (and don't) consider it an instance of the subclass.
        _ => false,
    }
}

impl<'db> Binding<'db> {
    /// Is a type variable returned from a constructor method a representation of the self type?
    ///
    /// Handles `typing.Self` annotations and `__new__` methods returning `T` where `self:
    /// type[T]`.
    fn is_self_like_constructor_return_typevar(
        &self,
        db: &'db dyn Db,
        return_typevar: BoundTypeVarInstance<'db>,
    ) -> bool {
        if return_typevar.typevar(db).is_self(db) {
            return true;
        }

        let Some(cls_parameter_ty) = self
            .signature
            .parameters()
            .get(0)
            .map(Parameter::annotated_type)
        else {
            return false;
        };

        let Type::SubclassOf(subclass_of) = cls_parameter_ty.resolve_type_alias(db) else {
            return false;
        };
        let Some(cls_typevar) = subclass_of.into_type_var() else {
            return false;
        };

        cls_typevar.typevar(db).identity(db) == return_typevar.typevar(db).identity(db)
    }

    /// Whether this constructor method declares that it returns the constructed instance itself,
    /// rather than a type of its own, such as a subclass or a fixed specialization.
    fn returns_constructed_instance(&self, db: &'db dyn Db) -> bool {
        let return_ty = self.unspecialized_return_type(db);
        self.constructor_context
            .is_some_and(|context| return_ty == context.instance_type())
            || return_ty
                .as_typevar()
                .is_some_and(|typevar| self.is_self_like_constructor_return_typevar(db, typevar))
    }

    pub(super) fn set_constructor_context(
        &mut self,
        db: &'db dyn Db,
        constructor_context: ConstructorContext<'db>,
    ) {
        self.constructor_context = Some(constructor_context);
        self.return_ty = self.initial_return_type(db);
    }

    pub(super) fn initial_return_type(&self, db: &'db dyn Db) -> Type<'db> {
        self.unspecialized_return_type(db)
    }

    /// Return the declared return type after constructor normalization, but before applying any
    /// specialization inferred for this overload.
    pub(crate) fn unspecialized_return_type(&self, db: &'db dyn Db) -> Type<'db> {
        self.normalized_constructor_return(db)
            .unwrap_or(self.signature.return_ty)
    }

    /// Normalize constructor return type. There are a few special cases we have to handle for
    /// constructors:
    ///
    ///   * `__init__` methods always return `None`, but for the purposes of type inference we want
    ///     to treat them as returning the constructed instance type.
    ///
    ///   * If a `__new__` method (or metaclass `__call__`) has no annotated return type (or is
    ///     annotated with an unknown return type), treat it as returning the constructed instance
    ///     type.
    ///
    ///   * If a `__new__` method returns `typing.Self` or `T` where the first parameter to
    ///     `__new__` is annotated as `type[T]`, replace it with the instance type.
    ///
    /// Although these cases should be resolved correctly later by the specialization machinery, we
    /// need to unwrap these early in case the constructed instance type is generic. Literal
    /// promotion and reverse inference from type context need to be able to see into the generic
    /// instance type.
    ///
    /// Return `None` if this is not a constructor call.
    fn normalized_constructor_return(&self, db: &'db dyn Db) -> Option<Type<'db>> {
        let constructor_context = self.constructor_context?;
        let instance_type = constructor_context.instance_type();

        match (
            constructor_context.kind(),
            self.signature.return_ty.resolve_type_alias(db),
        ) {
            (ConstructorCallableKind::Init, _) => Some(instance_type),
            (_, ty) if ty.is_unknown() => Some(instance_type),
            (ConstructorCallableKind::New, Type::TypeVar(typevar))
                if self.is_self_like_constructor_return_typevar(db, typevar) =>
            {
                Some(instance_type)
            }
            _ => Some(self.signature.return_ty),
        }
    }
}

/// Replace every type parameter a specialization still maps to itself with `Unknown`.
///
/// Such an entry means nothing was inferred for that parameter. That is fine while the
/// specialization is internal, but the constructed type is what everyone downstream reads, and a
/// type variable belonging to the callee's own signature means nothing to them.
fn erase_unsolved<'db>(
    db: &'db dyn Db,
    specialization: Specialization<'db>,
) -> Specialization<'db> {
    let generic_context = specialization.generic_context(db);
    let types: Box<[_]> = generic_context
        .variables(db)
        .zip(specialization.types(db))
        .map(|(variable, mapped_ty)| match mapped_ty {
            Type::TypeVar(mapped) if *mapped == variable => Type::unknown(),
            ty => *ty,
        })
        .collect();
    Specialization::new(
        db,
        generic_context,
        types,
        specialization.materialization_kind(db),
        None,
        specialization.projections(db).to_vec().into_boxed_slice(),
    )
}
