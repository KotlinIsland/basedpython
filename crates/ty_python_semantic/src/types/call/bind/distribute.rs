//! distributing a call over the alternatives of a union argument (basedpython)
//!
//! a generic callable has every instance of its signature at once, so it is an intersection of
//! those instances, and applying an intersection of callables to a union applies it to each
//! alternative:
//!
//! ```py
//! class A[out B, out C]:
//!     def __init__(self, x: tuple[B, C]): ...
//!
//! def m(a: tuple[int, int] | tuple[str, str]):
//!     A(a)  # A[int, int] | A[str, str]
//! ```
//!
//! solving the call once for the whole argument gives `A[int | str, int | str]` instead, which
//! also holds a mixed pair that `a` never is. a written intersection is called the same way: no
//! element of `((int) -> int) & ((str) -> str)` accepts an `int | str`, but one accepts each
//! alternative

use itertools::Either;

use super::{
    Binding, BindingError, Bindings, BindingsElement, CallableBinding, CallableItem,
    CheckTypesMode, ItemCombination, generic_context_has_parameter_pack,
};
use crate::Db;
use crate::types::ProgramEnvironment;
use crate::types::call::CallErrorKind;
use crate::types::call::arguments::{CallArguments, DistributesOver, PickedAlternatives};
use crate::types::constraints::ConstraintSetBuilder;
use crate::types::function::FunctionType;
use crate::types::generics::Specialization;
use crate::types::infer::TypeContextKind;
use crate::types::reified_infer::{can_test_alternatives, records_type_arguments};
use crate::types::set_theoretic::{IntersectionElements, IntersectionType};
use crate::types::variance::VarianceInferable;
use crate::types::visitor::any_over_type_expanding_aliases;
use crate::types::{
    ClassType, DynamicType, KnownInstanceType, Type, TypeContext, TypeVarVariance, UnionType,
};

/// the most alternatives one call is solved for. what a call returns for each is an argument of
/// the next call, so a chain of calls would multiply them without end
const MAX_DISTRIBUTED_CASES: usize = 64;

/// a call evaluated separately for each alternative of its union arguments
#[derive(Debug, Clone, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct DistributedCall<'db> {
    /// whether the call also accepts the whole arguments at once and solves every type parameter
    /// from them
    solves_whole: bool,
    /// the call as it was checked for each alternative, in the order of the union
    cases: Box<[DistributedCase<'db>]>,
}

#[derive(Debug, Clone, get_size2::GetSize, salsa::SalsaValue)]
struct DistributedCase<'db> {
    arguments: PickedAlternatives<'db>,
    element: BindingsElement<'db>,
}

/// what a distributed call of a generic function or class solved it to, for whatever reads the
/// call after inference
#[salsa::interned(debug, heap_size=ruff_memory_usage::heap_size)]
pub struct DistributedSolution<'db> {
    #[returns(deref)]
    pub(crate) rows: Box<[SolvedRow<'db>]>,
}

// The Salsa heap is tracked separately.
impl get_size2::GetSize for DistributedSolution<'_> {}

/// one alternative of the union arguments of a distributed call
#[derive(Debug, Clone, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub struct SolvedRow<'db> {
    /// each distributed argument, by its position in the call, and the alternative it takes here
    pub(crate) arguments: PickedAlternatives<'db>,
    /// what the type parameters of the called function are solved to. `None` for a class, whose
    /// instances say what it was solved to
    pub(crate) specialization: Option<Specialization<'db>>,
    pub(crate) callee: SolvedCallee<'db>,
    pub(crate) return_type: Type<'db>,
}

/// what a row calls, which tells the operands of a callee written `A[int] & A[str]` apart
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) enum SolvedCallee<'db> {
    Function(Type<'db>),
    /// a class, by the instance type it constructs
    Constructor(Type<'db>),
}

impl<'db> BindingsElement<'db> {
    fn solved_row(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        arguments: &[(usize, Type<'db>)],
    ) -> Option<SolvedRow<'db>> {
        let [item] = self.items.as_slice() else {
            return None;
        };
        let (callee, specialization) = match item {
            CallableItem::Regular(callable) => (
                SolvedCallee::Function(callable.callable_type),
                called_signature(callable)?.merged_specialization(db, env),
            ),
            CallableItem::Constructor(constructor) => (
                SolvedCallee::Constructor(constructor.constructed_instance_type()),
                None,
            ),
        };
        Some(SolvedRow {
            arguments: arguments.into(),
            specialization,
            callee,
            return_type: self.return_type(db, env),
        })
    }
}

impl<'db> DistributedCall<'db> {
    /// whether the call binds for each alternative
    pub(super) fn as_result(&self, db: &'db dyn Db) -> Result<(), CallErrorKind> {
        self.cases
            .iter()
            .try_for_each(|case| case.element.as_result(db))
    }

    /// drop `errors` from each signature the call reaches for each alternative
    pub(super) fn drop_errors(&mut self, errors: &[BindingError<'db>]) {
        let mut elements = Vec::from_iter(self.cases.iter_mut().map(|case| &mut case.element));
        while let Some(element) = elements.pop() {
            for item in element.items_mut() {
                for signature in &mut item.callable_mut().overloads {
                    signature.errors.retain(|error| !errors.contains(error));
                }
                if let Some(constructor) = item.as_constructor_mut()
                    && let Some(downstream) = constructor.downstream_constructor_mut()
                {
                    elements.extend(&mut downstream.elements);
                }
            }
        }
    }

    /// the union of what the call returns for each alternative
    pub(super) fn return_type(&self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Type<'db> {
        UnionType::from_elements(
            db,
            env,
            self.cases
                .iter()
                .map(|case| case.element.return_type(db, env)),
        )
    }

    fn solution(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<DistributedSolution<'db>> {
        let rows = self
            .cases
            .iter()
            .map(|case| case.element.solved_row(db, env, &case.arguments))
            .collect::<Option<Box<[_]>>>()?;
        Some(DistributedSolution::new(db, rows))
    }
}

impl<'db> Bindings<'db> {
    /// solve the call once for its whole arguments, wherever they have a solution
    pub(crate) fn undistribute(&mut self) {
        for element in &mut self.elements {
            if element
                .distributed
                .as_ref()
                .is_some_and(|distributed| distributed.solves_whole)
            {
                element.distributed = None;
            }
        }
    }

    /// whether the call is solved for each alternative of an argument
    pub(crate) fn is_distributed(&self) -> bool {
        self.elements
            .iter()
            .any(|element| element.distributed.is_some())
    }

    /// the bindings that decide what the call returns: those of each alternative of a call
    /// distributed over its union arguments, and otherwise those of the call itself
    pub(crate) fn iter_deciding(&self) -> impl Iterator<Item = &CallableBinding<'db>> {
        self.elements
            .iter()
            .flat_map(|element| match &element.distributed {
                Some(distributed) => Either::Left(
                    distributed
                        .cases
                        .iter()
                        .flat_map(|case| case.element.callables()),
                ),
                None => Either::Right(element.callables()),
            })
    }

    /// [`Self::iter_deciding`], for a caller that changes what they return
    pub(crate) fn iter_deciding_mut(&mut self) -> impl Iterator<Item = &mut CallableBinding<'db>> {
        self.elements
            .iter_mut()
            .flat_map(|element| match &mut element.distributed {
                Some(distributed) => Either::Left(
                    distributed
                        .cases
                        .iter_mut()
                        .flat_map(|case| case.element.callables_mut()),
                ),
                None => Either::Right(element.items.iter_mut().map(CallableItem::callable_mut)),
            })
    }

    /// what the call solved the one function or class it calls to, if it was distributed over
    /// its union arguments, or chose one of the specializations the callee names
    pub(crate) fn distributed_solution(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<DistributedSolution<'db>> {
        let [element] = self.elements.as_slice() else {
            return None;
        };
        if let Some(distributed) = &element.distributed {
            return distributed.solution(db, env);
        }
        (element.combination == ItemCombination::FirstMatch)
            .then(|| element.solved_row(db, env, &[]))
            .flatten()
            .map(|row| DistributedSolution::new(db, Box::from([row])))
    }
}

/// the one signature a call of `callable` can reach, whatever the types of its arguments
fn called_signature<'a, 'db>(callable: &'a CallableBinding<'db>) -> Option<&'a Binding<'db>> {
    match callable.overloads() {
        [signature] => Some(signature),
        overloads => overloads.get(callable.matching_overload_before_type_checking?),
    }
}

/// a constructor call reaches the signature of each constructor method in turn
fn called_signatures<'a, 'db>(
    item: &'a CallableItem<'db>,
) -> Vec<(&'a CallableBinding<'db>, &'a Binding<'db>)> {
    let callable = item.callable();
    let mut signatures = Vec::from_iter(called_signature(callable).map(|it| (callable, it)));
    if let Some(downstream) = item
        .as_constructor()
        .and_then(|constructor| constructor.downstream_constructor())
    {
        signatures.extend(downstream.iter_callable_items().flat_map(called_signatures));
    }
    signatures
}

fn mentions_typevar<'db>(db: &'db dyn Db, env: &ProgramEnvironment<'db>, ty: Type<'db>) -> bool {
    any_over_type_expanding_aliases(db, env, ty, |nested| matches!(nested, Type::TypeVar(_)))
}

/// whether specializing `ty` once by a union is the union of specializing it by each member, as
/// it is for `T`, `T | None` and `T?`
fn distributes_trivially<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> bool {
    match ty.resolve_type_alias(db) {
        Type::TypeVar(_) => true,
        Type::Union(union) => union
            .elements(db)
            .iter()
            .all(|element| distributes_trivially(db, env, *element)),
        // `Some[int] | Some[str]` is `Some[int | str]`, since one holds a single value
        Type::KnownInstance(KnownInstanceType::WrappedOptional(present)) => {
            distributes_trivially(db, env, present.inner(db))
        }
        ty => !mentions_typevar(db, env, ty),
    }
}

/// a signature that narrows what it is called with says something of the whole argument, and a
/// false answer for one alternative's `T` does not rule out another's
fn narrows(signature: &Binding<'_>) -> bool {
    !signature.signature.narrowing_guards.is_empty()
        || matches!(
            signature.signature.return_ty,
            Type::TypeIs(_) | Type::TypeGuard(_)
        )
}

impl<'db> BindingsElement<'db> {
    /// this element as it is before its arguments are checked, if the call could be distributed
    /// over them. checking discards what a failed call did not reach, so it can't start from there
    pub(super) fn distribution_template(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        call_arguments: &CallArguments<'_, 'db>,
        call_expression_tcx: TypeContext<'db>,
        dataclass_field_specifiers: &[Type<'db>],
    ) -> Option<Box<Self>> {
        if call_expression_tcx.is_pending()
            || self.combination == ItemCombination::UnsafeUnion
            || dataclass_field_specifiers.contains(&self.callable_type)
            || !call_arguments.has_alternatives(db, env, self.distributes_over())
        {
            return None;
        }
        let distributes = match self.items.as_slice() {
            [item] => {
                let signatures = called_signatures(item);
                signatures
                    .iter()
                    .any(|(_, signature)| signature.signature.generic_context.is_some())
                    && signatures.iter().all(|(_, signature)| {
                        !signature.is_partial_application
                            && !narrows(signature)
                            && signature.signature.generic_context.is_none_or(|context| {
                                !generic_context_has_parameter_pack(db, context)
                                    // `_` leaves out one type argument, so `f[_](x)` calls one
                                    // specialization whatever `x` is
                                    && !context.variables(db).any(|typevar| typevar.is_hole(db))
                            })
                    })
            }
            items => items.iter().all(|item| {
                item.callable()
                    .overloads()
                    .iter()
                    .all(|signature| !signature.is_partial_application && !narrows(signature))
            }),
        };
        distributes.then(|| Box::new(self.clone()))
    }

    fn distributes_over(&self) -> DistributesOver {
        if self.items.len() == 1 {
            DistributesOver::Unions
        } else {
            DistributesOver::UnionsAndConstraints
        }
    }

    /// evaluate this element, already checked against `call_arguments`, for each alternative of
    /// the union arguments, and keep that where it says more than the direct check. the call is
    /// one of `callees` that a union callee makes of the arguments
    #[expect(clippy::too_many_arguments)]
    pub(super) fn distribute(
        &mut self,
        mut template: Box<Self>,
        callees: usize,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        constraints: &ConstraintSetBuilder<'db>,
        call_arguments: &CallArguments<'_, 'db>,
        call_expression_tcx: TypeContext<'db>,
        dataclass_field_specifiers: &[Type<'db>],
    ) {
        // an error about an argument that is not split is the same for each alternative. it is
        // reported once, or made good by a conversion, whichever way the call is solved
        let takes_part = |index: &usize| {
            let [item] = template.items.as_slice() else {
                return true;
            };
            called_signatures(item).iter().any(|(callable, signature)| {
                signature
                    .matched_argument_for_call_argument(callable, *index)
                    .is_some_and(|matched| {
                        matched.parameters.iter().any(|parameter| {
                            let parameters = signature.signature.parameters();
                            mentions_typevar(db, env, parameters[parameter.index].annotated_type())
                        })
                    })
            })
        };
        let split = Vec::from_iter(
            call_arguments
                .split(db, env, template.distributes_over())
                .filter(takes_part),
        );
        let direct_errors = self
            .errors_beside(db, &split)
            .map(|errors| Vec::from_iter(errors.into_iter().cloned()));
        let direct_succeeds = direct_errors.is_some();
        let mut shared_errors = direct_errors;
        let direct_solved = match template.items.as_slice() {
            [_] => self.solved_typevars(db, env),
            // an element that accepts the whole argument answers for every alternative
            _ if direct_succeeds => return,
            _ => Vec::new(),
        };
        let direct_solves = direct_succeeds && direct_solved.iter().all(|solved| *solved);
        if direct_solves && !self.can_be_told_apart(db, env, call_arguments) {
            return;
        }
        if direct_solves
            && let [CallableItem::Regular(callable)] = self.items.as_slice()
            && called_signature(callable).is_none_or(|signature| {
                distributes_trivially(db, env, signature.signature.return_ty)
            })
        {
            return;
        }

        // the direct result is the best there is where it is what the call is expected to give, and
        // the results of the alternatives can't be a narrower one
        let expected = call_expression_tcx.expected_type().filter(|_| {
            matches!(
                call_expression_tcx.kind(),
                TypeContextKind::Expected { .. } | TypeContextKind::CollectionPeer
            )
        });
        if direct_solves
            && !self.may_be_narrowed(db, env, call_arguments)
            && expected.is_none_or(|expected| {
                self.return_type(db, env)
                    .is_assignable_to(db, env, expected)
            })
        {
            return;
        }

        let limit = MAX_DISTRIBUTED_CASES / callees.max(1);
        let Some(alternatives) =
            call_arguments.distributed(db, env, template.distributes_over(), limit, |index| {
                split.contains(&index)
            })
        else {
            return;
        };

        template.reset(db);
        let mut cases = Vec::with_capacity(alternatives.len());
        for (alternatives, arguments) in &alternatives {
            let mut case = (*template).clone();
            for item in &mut case.items {
                item.match_parameters(db, env, arguments);
            }
            case.check_types(
                db,
                env,
                constraints,
                arguments,
                call_expression_tcx,
                dataclass_field_specifiers,
                CheckTypesMode::Finalize,
            );
            let Some(errors) = case.errors_beside(db, &split) else {
                return;
            };
            match &shared_errors {
                Some(shared) if !shared.iter().eq(errors.iter().copied()) => return,
                Some(_) => {}
                None => shared_errors = Some(errors.into_iter().cloned().collect()),
            }
            cases.push(DistributedCase {
                arguments: alternatives.clone(),
                element: case,
            });
        }

        let distributed = DistributedCall {
            solves_whole: direct_solves,
            cases: cases.into_boxed_slice(),
        };
        let cases = &distributed.cases;
        if direct_succeeds {
            let return_type = distributed.return_type(db, env);
            let direct = self.return_type(db, env);
            let solves_more = || {
                let cases = Vec::from_iter(
                    cases
                        .iter()
                        .map(|case| case.element.solved_typevars(db, env)),
                );
                direct_solved.iter().enumerate().any(|(index, solved)| {
                    !solved
                        && cases
                            .iter()
                            .all(|case| case.get(index).copied().unwrap_or(false))
                })
            };
            let fits_better = || {
                expected.is_some_and(|expected| {
                    !direct.is_assignable_to(db, env, expected)
                        && return_type.is_assignable_to(db, env, expected)
                })
            };
            let is_narrower = || {
                return_type.is_subtype_of(db, env, direct)
                    && !direct.is_subtype_of(db, env, return_type)
            };
            if !(is_narrower() || fits_better() || solves_more()) {
                return;
            }
        } else if let Some(first) = cases.first() {
            // the bindings that rejected the whole argument have errors that no longer hold
            self.items.clone_from(&first.element.items);
        }
        self.distributed = Some(Box::new(distributed));
    }

    /// the errors of a call that fails for no reason but arguments that are not in `split`, which
    /// are none where it succeeds, and `None` where it fails for another reason
    fn errors_beside(&self, db: &'db dyn Db, split: &[usize]) -> Option<Vec<&BindingError<'db>>> {
        if self.as_result(db).is_ok() {
            return Some(Vec::new());
        }
        let [item] = self.items.as_slice() else {
            return None;
        };
        let mut errors = Vec::new();
        let is_beside = |error: &BindingError<'db>| {
            matches!(
                error,
                BindingError::InvalidArgumentType {
                    argument_index: Some(index),
                    last_argument_index: None,
                    ..
                } if !split.contains(index)
            )
        };
        let mut items = vec![item];
        while let Some(item) = items.pop() {
            let callable = item.callable();
            let [signature] = callable.overloads() else {
                return None;
            };
            if callable.dunder_call_is_possibly_unbound
                || !callable.applications_not_evaluated(|_| true).is_empty()
                || !signature.errors.iter().all(is_beside)
            {
                return None;
            }
            errors.extend(&signature.errors);
            if let Some(downstream) = item
                .as_constructor()
                .and_then(|constructor| constructor.downstream_constructor())
            {
                items.extend(downstream.iter_callable_items());
            }
        }
        Some(errors)
    }

    /// whether the results for the alternatives of an argument can be narrower than the result
    /// for the whole of it. a `list[int] | list[str]` is no `list[int | str]`, so they can't where
    /// each type variable an alternative solves is used invariantly by the result, or not at all
    fn may_be_narrowed(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        call_arguments: &CallArguments<'_, 'db>,
    ) -> bool {
        self.items.iter().any(|item| {
            let signatures = called_signatures(item);
            signatures.is_empty()
                || signatures.iter().any(|(callable, signature)| {
                    let result = signature.unspecialized_return_type(db);
                    call_arguments
                        .split(db, env, self.distributes_over())
                        .filter_map(|index| {
                            signature.matched_argument_for_call_argument(callable, index)
                        })
                        .flat_map(|matched| &matched.parameters)
                        .any(|parameter| {
                            let parameters = signature.signature.parameters();
                            any_over_type_expanding_aliases(
                                db,
                                env,
                                parameters[parameter.index].annotated_type(),
                                |ty| {
                                    ty.as_typevar().is_some_and(|typevar| {
                                        matches!(
                                            result
                                                .variance_of(db, env, typevar.identity(db))
                                                .evaluate(db),
                                            TypeVarVariance::Covariant
                                                | TypeVarVariance::Contravariant
                                        )
                                    })
                                },
                            )
                        })
                })
        })
    }

    /// whether a callee that is given its type arguments at runtime can be given those of the
    /// alternative an argument turns out to be. where no test tells, it is given one solution
    /// that covers them all, which is then what the call results in. a callee that erases them
    /// is not told anything
    fn can_be_told_apart(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        call_arguments: &CallArguments<'_, 'db>,
    ) -> bool {
        // a call written in basedpython also gives them to a function that only passes them on,
        // and to a class, whose instances record them
        let is_lowered = call_arguments
            .call_file()
            .is_some_and(|file| file.source_type(db).is_basedpython());
        let takes_type_arguments = |function: FunctionType<'db>| {
            function.is_unspecialized_reified(db)
                || is_lowered && function.is_unspecialized_forwarding(db)
        };
        let reifies = self.items.iter().any(|item| match item {
            // the callee of a constructor's binding is its `__init__` or `__new__`
            CallableItem::Constructor(constructor) => constructor
                .constructed_class_literal(db, env)
                .is_some_and(|class| {
                    class
                        .as_static()
                        .is_some_and(|class| class.inherits_reification(db))
                        || is_lowered && records_type_arguments(db, env, class)
                }),
            CallableItem::Regular(callable) => match callable.signature_type {
                Type::FunctionLiteral(function) => takes_type_arguments(function),
                Type::BoundMethod(method) => method.function(db).is_some_and(takes_type_arguments),
                _ => false,
            },
        });
        !reifies
            || call_arguments
                .unions(db, env)
                .all(|union| can_test_alternatives(db, env, call_arguments.call_file(), union))
    }

    /// whether the check of the one item solved each type variable of the signatures it calls
    fn solved_typevars(&self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Vec<bool> {
        self.items
            .iter()
            .flat_map(called_signatures)
            .filter_map(|(_, signature)| signature.partial_specialization(db, env))
            .flat_map(|specialization| specialization.types(db))
            .map(|ty| *ty != Type::Dynamic(DynamicType::UnspecializedTypeVar))
            .collect()
    }

    fn reset(&mut self, db: &'db dyn Db) {
        self.distributed = None;
        for item in &mut self.items {
            item.reset(db);
        }
    }
}

impl<'db> CallableItem<'db> {
    fn reset(&mut self, db: &'db dyn Db) {
        let callable = self.callable_mut();
        callable.overload_call_result = None;
        callable.matching_overload_before_type_checking = None;
        for overload in &mut callable.overloads {
            overload.reset(db);
        }
        if let Some(downstream) = self
            .as_constructor_mut()
            .and_then(|constructor| constructor.downstream_constructor_mut())
        {
            for element in &mut downstream.elements {
                element.reset(db);
            }
        }
    }
}

/// whether `ty` is an intersection of explicit specializations of one class or function, as the
/// callee `A[int] & A[str]` is
pub(crate) fn are_specializations_of_one<'db>(db: &'db dyn Db, ty: Type<'db>) -> bool {
    let Type::Intersection(intersection) = ty else {
        return false;
    };
    let specialized = |ty: Type<'db>| match ty {
        // a `TypedDict` is built from its fields rather than called
        Type::GenericAlias(alias) if !ClassType::Generic(alias).is_typed_dict(db) => {
            Some(Either::Left(alias.origin(db)))
        }
        Type::FunctionLiteral(function) if function.updated_signature(db).is_some() => {
            Some(Either::Right(function.literal(db)))
        }
        _ => None,
    };
    let mut operands = intersection.positive(db).iter().copied().map(specialized);
    intersection.negative(db).is_empty()
        && operands
            .next()
            .flatten()
            .is_some_and(|first| operands.all(|operand| operand == Some(first)))
}

/// the callee `left & right`, where both are specializations of one class or function. each is a
/// signature of its own to call, so none is left out for being a subtype of another, as
/// `A[bool]` is of `A[int]` where `A` is covariant
pub(crate) fn specializations_of_one<'db>(
    db: &'db dyn Db,
    left: Type<'db>,
    right: Type<'db>,
) -> Option<Type<'db>> {
    let mut operands = match left {
        Type::Intersection(named) if are_specializations_of_one(db, left) => {
            named.positive(db).clone()
        }
        _ => IntersectionElements::from_iter([left]),
    };
    operands.insert(right);
    let callee = Type::Intersection(IntersectionType::new(
        db,
        operands,
        IntersectionElements::default(),
    ));
    are_specializations_of_one(db, callee).then_some(callee)
}

/// the first operand of the callee `A[int] & A[str]`, and the class it specializes. what makes a
/// class uncallable is said of the class, so it holds for the others as it does for this one
pub(crate) fn specialized_class<'db>(
    db: &'db dyn Db,
    ty: Type<'db>,
) -> Option<(Type<'db>, ClassType<'db>)> {
    let Type::Intersection(intersection) = ty else {
        return None;
    };
    let operand = *intersection.positive(db).iter().next()?;
    let Type::GenericAlias(alias) = operand else {
        return None;
    };
    are_specializations_of_one(db, ty).then_some((operand, ClassType::Generic(alias)))
}
