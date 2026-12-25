use super::context::InferContext;
use super::{ClassType, Signature, Type, TypeContext, UnionType};
use crate::Db;
use crate::place::Provenance;
use crate::types::call::bind::BindingError;
use crate::types::function::OverloadLiteral;
use crate::types::operator_domain::DunderStep;
use crate::types::{MemberLookupPolicy, PropertyInstanceType};
use crate::{Program, ProgramEnvironment};
use ruff_python_ast as ast;
use ruff_python_ast::helpers::TypeModifier;

mod arguments;
pub(crate) mod bind;
pub(super) use arguments::{Argument, CallArgument, CallArguments};
pub(super) use bind::{
    ArgumentParameter, Binding, Bindings, CallDiagnosticOverride, CallableBinding, MatchedArgument,
};
pub(crate) use bind::{
    CalledFunction, CalleeSolutions, DistributedSolution, SolvedCallee, SolvedRow,
    are_specializations_of_one, specializations_of_one, specialized_class,
};

/// The return type and deprecations retained from operator resolution.
#[derive(Clone, Debug, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) struct OperatorResult<'db> {
    pub(crate) return_type: Type<'db>,
    /// Deprecated implementations or overloads selected for the operation.
    pub(crate) deprecated_functions: Box<[OverloadLiteral<'db>]>,
}

impl<'db> OperatorResult<'db> {
    pub(super) fn from_bindings(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        bindings: &Bindings<'db>,
    ) -> Self {
        Self {
            return_type: bindings.return_type(db, env),
            deprecated_functions: bindings
                .deprecated_functions(db)
                .map(|(_, function)| function)
                .collect(),
        }
    }
}

/// Whether the right operand's reflected method has priority based on the possible runtime
/// classes of both operands.
///
/// `Possibly` requires preserving both dispatch results because the static types admit runtime
/// pairs for which either method has priority.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum ReflectedMethodPriority {
    Never,
    Possibly,
    Definitely,
}

/// Returns whether every inhabitant of `ty` has the same nominal runtime class.
///
/// This is intentionally conservative: a false negative only widens a binary operation's result,
/// while a false positive could discard a valid normal-method result.
fn has_exact_runtime_class<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> bool {
    match ty {
        Type::ClassLiteral(_) | Type::LiteralValue(_) => true,
        Type::NominalInstance(instance) => instance.class(db, env).is_final(db),
        Type::TypeAlias(alias) => has_exact_runtime_class(db, env, alias.value_type(db)),
        // basedpython: `final A` holds only values whose class is exactly `A`. a `final T`
        // holds values whose class is exactly whatever `T` is, which may be a subclass of its
        // bound
        Type::Restricted(restricted) => match restricted.value_type(db) {
            Type::NominalInstance(_) => restricted.modifier(db) == TypeModifier::Final,
            value => has_exact_runtime_class(db, env, value),
        },
        _ => false,
    }
}

/// Returns the nominal runtime class used to dispatch binary operators.
///
/// Instances dispatch through their nominal class, while class objects dispatch through their
/// metaclass.
fn operator_dispatch_class<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> Option<ClassType<'db>> {
    match ty {
        Type::ClassLiteral(class) => class.metaclass(db).to_class_type(db),
        // basedpython: a use-site modifier leaves the class the value dispatches through
        Type::Restricted(restricted) => operator_dispatch_class(db, env, restricted.value_type(db)),
        _ => ty.nominal_class(db, env),
    }
}

/// Classifies reflected-method priority from the operands' static types.
///
/// For example, an integer literal has exact runtime class `int`, so an `IntFlag` operand is
/// definitely a strict subclass. By contrast, an inhabitant of `Base` may itself have runtime
/// class `Child`, making reflected priority for `Base + Child` only possible.
///
/// ```python
/// class Base: ...
/// class Child(Base): ...
///
/// left: Base
/// right: Child
/// left + right
/// ```
fn reflected_method_priority<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    left_ty: Type<'db>,
    right_ty: Type<'db>,
) -> ReflectedMethodPriority {
    if left_ty == right_ty {
        return ReflectedMethodPriority::Never;
    }

    // Positive intersection components retain their nominal subclass relationships, even
    // when a negative component prevents a subtype check against the full intersection.
    // Any component can establish possible or definite priority for the reflected method.
    match (left_ty, right_ty) {
        (Type::Intersection(intersection), _) => {
            return intersection
                .positive_elements_or_object(db)
                .map(|left| reflected_method_priority(db, env, left, right_ty))
                .max()
                .unwrap_or(ReflectedMethodPriority::Never);
        }
        (_, Type::Intersection(intersection)) => {
            return intersection
                .positive_elements_or_object(db)
                .map(|right| reflected_method_priority(db, env, left_ty, right))
                .max()
                .unwrap_or(ReflectedMethodPriority::Never);
        }
        _ => {}
    }

    if let (Some(left_class), Some(right_class)) = (
        operator_dispatch_class(db, env, left_ty),
        operator_dispatch_class(db, env, right_ty),
    ) && left_class.class_literal(db) != right_class.class_literal(db)
        && right_class.is_subtype_of_class_literal(db, left_class.class_literal(db))
    {
        if has_exact_runtime_class(db, env, left_ty) {
            ReflectedMethodPriority::Definitely
        } else {
            ReflectedMethodPriority::Possibly
        }
    } else if right_ty.is_subtype_of(db, env, left_ty) {
        ReflectedMethodPriority::Possibly
    } else {
        ReflectedMethodPriority::Never
    }
}

/// The outcome of dispatching a rich comparison whose methods take their operands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) struct RichComparison<'db> {
    /// What the methods that may answer return, `None` when none can.
    pub(crate) answer: Option<Type<'db>>,
    /// Whether every method may hand the operand back, so that `==` and `!=` fall back to
    /// identity and the other operators raise a `TypeError`.
    pub(crate) falls_through: bool,
}

/// A rich comparison method takes the other operand but doesn't accept it. Python calls it
/// anyway, so nothing falls back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) struct RichComparisonNotAccepted;

impl<'db> Type<'db> {
    /// Return the result of dispatching a rich comparison method between two operands.
    ///
    /// A strict subclass on the right takes precedence over the normal method on the left.
    /// The caller remains responsible for operator-specific fallbacks such as identity-based
    /// equality when every comparison method may hand the operand back.
    pub(super) fn try_call_rich_comparison_dunder(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        left: Type<'db>,
        right: Type<'db>,
        dunder: &'static str,
        reflected_dunder: &'static str,
        policy: MemberLookupPolicy,
    ) -> Result<RichComparison<'db>, RichComparisonNotAccepted> {
        let call_dunder = |name, receiver: Type<'db>, operand: Type<'db>| {
            DunderStep::of(db, env, operand, |argument| {
                let mut arguments = CallArguments::positional([argument]);
                if let Type::Intersection(intersection) = receiver {
                    intersection
                        .try_call_dunder_with_policy(
                            db,
                            env,
                            receiver,
                            name,
                            &mut arguments,
                            TypeContext::default(),
                            policy,
                        )
                        .map(|bindings| {
                            (
                                bindings.return_type(db, env),
                                bindings.may_reject_by_value(db, env, argument),
                            )
                        })
                } else {
                    receiver
                        .try_call_dunder_with_policy(
                            db,
                            env,
                            name,
                            &mut arguments,
                            TypeContext::default(),
                            policy,
                        )
                        .map(|bindings| {
                            (
                                bindings.return_type(db, env),
                                bindings.may_reject_by_value(db, env, argument),
                            )
                        })
                }
            })
        };

        let dispatch = match reflected_method_priority(db, env, left, right) {
            ReflectedMethodPriority::Never => {
                DunderStep::in_order(call_dunder(dunder, left, right), || {
                    call_dunder(reflected_dunder, right, left)
                })
            }
            ReflectedMethodPriority::Possibly => DunderStep::either_order(
                call_dunder(dunder, left, right),
                call_dunder(reflected_dunder, right, left),
            ),
            ReflectedMethodPriority::Definitely => {
                DunderStep::in_order(call_dunder(reflected_dunder, right, left), || {
                    call_dunder(dunder, left, right)
                })
            }
        }
        .map_err(|_| RichComparisonNotAccepted)?;

        Ok(RichComparison {
            answer: (!dispatch.answers.is_empty()).then(|| {
                UnionType::from_elements(
                    db,
                    env,
                    dispatch
                        .answers
                        .iter()
                        .map(|return_ty| return_ty.without_not_implemented(db)),
                )
            }),
            falls_through: dispatch.falls_through,
        })
    }

    /// Memoize the return type and deprecations from binary dunder resolution, without retaining
    /// the full call bindings or repeating overload selection at each expression.
    /// Returns `None` if resolution fails; callers remain responsible for call-site diagnostics.
    pub(crate) fn try_call_bin_op_result(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        left_ty: Type<'db>,
        op: ast::Operator,
        right_ty: Type<'db>,
    ) -> Option<&'db OperatorResult<'db>> {
        Self::try_call_bin_op_result_with_tcx(
            db,
            env,
            left_ty,
            op,
            right_ty,
            TypeContext::default(),
        )
    }

    /// Like [`Self::try_call_bin_op_result`], but forwards the outer type context (the expected
    /// type of the whole expression) into the dunder call, so that a `Never`-defaulted output
    /// parameter can widen to the assignment target — e.g. `x: list[int | None] = a + a`.
    pub(crate) fn try_call_bin_op_result_with_tcx(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        left_ty: Type<'db>,
        op: ast::Operator,
        right_ty: Type<'db>,
        tcx: TypeContext<'db>,
    ) -> Option<&'db OperatorResult<'db>> {
        #[salsa::tracked(returns(ref), cycle_initial=|_, _, _, _, _, _, _, _| None, heap_size=ruff_memory_usage::heap_size)]
        fn try_call_bin_op_result_impl<'db>(
            db: &'db dyn Db,
            program: Program<'db>,
            left_ty: Type<'db>,
            op: ast::Operator,
            right_ty: Type<'db>,
            tcx: TypeContext<'db>,
        ) -> Option<OperatorResult<'db>> {
            let env = &ProgramEnvironment::from_program(program);
            Type::try_call_bin_op_with_policy(
                db,
                env,
                left_ty,
                op,
                right_ty,
                tcx,
                MemberLookupPolicy::default(),
            )
            .ok()
            .map(|bindings| {
                let result = OperatorResult::from_bindings(db, env, &bindings);
                OperatorResult {
                    return_type: result.return_type.without_not_implemented(db),
                    ..result
                }
            })
        }

        try_call_bin_op_result_impl(db, env.program(db), left_ty, op, right_ty, tcx).as_ref()
    }

    /// basedpython: whether this operation resolves to the method named `method` bound to
    /// `receiver`, which is one of the two operands
    ///
    /// a fold that knows more about an operation than its declared return type says, such as
    /// `tuple.__mul__` repeating the tuple's elements, applies only when the operation resolves
    /// to that method. this is ty's own dispatch, which asks the left operand first; cpython
    /// instead offers a multiplication to both operands' number protocols before it repeats a
    /// sequence, so an `int` subclass whose `__rmul__` answers something else wins there and not
    /// here — the divergence every binary operation in ty already has
    pub(crate) fn bin_op_calls_method_of(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        left_ty: Type<'db>,
        op: ast::Operator,
        right_ty: Type<'db>,
        receiver: Type<'db>,
        method: &str,
    ) -> bool {
        Self::try_call_bin_op(db, env, left_ty, op, right_ty).is_ok_and(|bindings| {
            bindings.single_element().is_some_and(|binding| {
                matches!(
                    binding.callable_type,
                    Type::BoundMethod(bound)
                        if bound.self_instance(db) == receiver
                            && bound.function(db).is_some_and(|function| function.name(db) == method)
                )
            })
        })
    }

    pub(crate) fn try_call_bin_op(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        left_ty: Type<'db>,
        op: ast::Operator,
        right_ty: Type<'db>,
    ) -> Result<Bindings<'db>, CallBinOpError> {
        Self::try_call_bin_op_with_policy(
            db,
            env,
            left_ty,
            op,
            right_ty,
            TypeContext::default(),
            MemberLookupPolicy::default(),
        )
    }

    pub(crate) fn try_call_bin_op_with_policy(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        left_ty: Type<'db>,
        op: ast::Operator,
        right_ty: Type<'db>,
        tcx: TypeContext<'db>,
        policy: MemberLookupPolicy,
    ) -> Result<Bindings<'db>, CallBinOpError> {
        // We either want to call lhs.__op__ or rhs.__rop__. The full decision tree from
        // the Python spec [1] is:
        //
        //   - If rhs is a (proper) subclass of lhs, and it provides a different
        //     implementation of __rop__, use that.
        //   - Otherwise, if lhs implements __op__, use that.
        //   - Otherwise, if lhs and rhs are different types, and rhs implements __rop__,
        //     use that.
        //
        // [1] https://docs.python.org/3/reference/datamodel.html#object.__radd__

        // Runtime classes determine reflected priority, but static operand types may only
        // establish that priority conditionally.
        let reflected_priority = reflected_method_priority(db, env, left_ty, right_ty);

        let call_dunder = |receiver: Type<'db>, name: &str, operand: Type<'db>| {
            DunderStep::of(db, env, operand, |argument| {
                receiver
                    .try_call_dunder_with_policy(
                        db,
                        env,
                        name,
                        &mut CallArguments::positional([argument]),
                        tcx,
                        policy,
                    )
                    .map(|bindings| {
                        let may_reject = bindings.may_reject_by_value(db, env, argument);
                        (bindings, may_reject)
                    })
            })
        };
        let normal = || call_dunder(left_ty, op.dunder(), right_ty);
        let reflected = || call_dunder(right_ty, op.reflected_dunder(), left_ty);

        let left_class = left_ty.to_meta_type(db, env);
        let right_class = right_ty.to_meta_type(db, env);
        let dispatch = if reflected_priority != ReflectedMethodPriority::Never
            && let reflected_dunder = op.reflected_dunder()
            && let rhs_reflected = right_class.member(db, env, reflected_dunder).place
            // TODO: if `rhs_reflected` is possibly unbound, we should union the two possible
            // Bindings together
            && !rhs_reflected.is_undefined()
            && !rhs_reflected
                .is_equal_ignoring_provenance(left_class.member(db, env, reflected_dunder).place)
        {
            if reflected_priority == ReflectedMethodPriority::Definitely {
                DunderStep::in_order(reflected(), normal)
            } else {
                DunderStep::either_order(reflected(), normal())
            }
        } else if left_ty == right_ty {
            // python asks the reflected dunder only of an operand of another type
            DunderStep::in_order(normal(), || DunderStep::Rejects)
        } else {
            DunderStep::in_order(normal(), reflected)
        }?;

        // every method may hand the operand back, and python then raises a `TypeError`
        if dispatch.falls_through {
            return Err(CallBinOpError::NotSupported);
        }
        let mut answers = dispatch.answers;
        Ok(if answers.len() == 1 {
            answers.remove(0)
        } else {
            let callable_type =
                UnionType::from_elements(db, env, answers.iter().map(Bindings::callable_type));
            Bindings::from_union(callable_type, answers)
        })
    }
}

/// Wraps a [`Bindings`] for an unsuccessful call with information about why the call was
/// unsuccessful.
///
/// The bindings are boxed so that we do not pass around large `Err` variants on the stack.
#[derive(Debug)]
pub(crate) struct CallError<'db>(pub(crate) CallErrorKind, pub(crate) Box<Bindings<'db>>);

impl<'db> CallError<'db> {
    /// The bindings the failed call produced. A binding error does not mean there
    /// is no useful binding: basedpython's implementation conversions read the
    /// matched parameter types out of a call whose argument the checker accepted
    /// only because a witness converts it.
    pub(crate) fn into_bindings(self) -> Bindings<'db> {
        *self.1
    }

    pub(crate) fn return_type(&self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Type<'db> {
        self.1.return_type(db, env)
    }

    /// Returns `Some(property)` if the call error was caused by an attempt to read a property
    /// that has no getter, and `None` otherwise.
    pub(crate) fn as_attempt_to_get_property_with_no_getter(
        &self,
    ) -> Option<PropertyInstanceType<'db>> {
        if self.0 != CallErrorKind::BindingError {
            return None;
        }
        self.1
            .iter_flat()
            .flatten()
            .flat_map(bind::Binding::errors)
            .find_map(|error| match error {
                BindingError::PropertyHasNoGetter(property) => Some(*property),
                _ => None,
            })
    }

    /// Returns `Some(property)` if the call error was caused by an attempt to set a property
    /// that has no setter, and `None` otherwise.
    pub(crate) fn as_attempt_to_set_property_with_no_setter(
        &self,
    ) -> Option<PropertyInstanceType<'db>> {
        if self.0 != CallErrorKind::BindingError {
            return None;
        }
        self.1
            .iter_flat()
            .flatten()
            .flat_map(bind::Binding::errors)
            .find_map(|error| match error {
                BindingError::PropertyHasNoSetter(property) => Some(*property),
                _ => None,
            })
    }

    /// Returns `Some(property)` if the call error was caused by an attempt to delete a property
    /// that has no deleter, and `None` otherwise.
    pub(crate) fn as_attempt_to_delete_property_with_no_deleter(
        &self,
    ) -> Option<PropertyInstanceType<'db>> {
        if self.0 != CallErrorKind::BindingError {
            return None;
        }
        self.1
            .iter_flat()
            .flatten()
            .flat_map(bind::Binding::errors)
            .find_map(|error| match error {
                BindingError::PropertyHasNoDeleter(property) => Some(*property),
                _ => None,
            })
    }

    pub(crate) fn report_diagnostics_with_override(
        &self,
        context: &InferContext<'db, '_>,
        node: ast::AnyNodeRef,
        overrides: &CallDiagnosticOverride<'_>,
    ) {
        self.1
            .report_diagnostics_with_override(context, node, overrides);
    }
}

/// The reason why calling a type failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) enum CallErrorKind {
    /// The type is not callable. For a union type, _none_ of the union elements are callable.
    NotCallable,

    /// The type is not callable with the given arguments.
    ///
    /// `BindingError` takes precedence over `PossiblyNotCallable`: for a union type, there might
    /// be some union elements that are not callable at all, but the call arguments are not
    /// compatible with at least one of the callable elements.
    BindingError,

    /// Not all of the elements of a union type are callable, but the call arguments are compatible
    /// with all of the callable elements.
    PossiblyNotCallable,
}

#[derive(Debug)]
pub(super) enum CallDunderError<'db> {
    /// The dunder attribute exists but it can't be called with the given arguments.
    ///
    /// This includes non-callable dunder attributes that are possibly unbound.
    CallError(CallErrorKind, Box<Bindings<'db>>, Provenance<'db>),

    /// The type has the specified dunder method and it is callable
    /// with the specified arguments without any binding errors
    /// but it is possibly unbound.
    PossiblyUnbound {
        // Describes the places where the dunder was indeed defined.
        bindings: Box<Bindings<'db>>,

        // Lists the types on which the dunder was undefined (e.g., the specific
        // members of a union on which the dunder was missing). `None` means
        // that the call path does not track where the dunder may be unbound.
        unbound_on: Option<Box<[Type<'db>]>>,
    },

    /// The dunder method with the specified name is missing.
    MethodNotAvailable,
}

impl<'db> CallDunderError<'db> {
    /// A method can be deprecated even when it is missing on some union members or its
    /// signature rejects the implicit call.
    pub(super) fn deprecated_functions(
        &self,
        db: &'db dyn Db,
    ) -> impl Iterator<Item = OverloadLiteral<'db>> {
        let bindings = match self {
            Self::CallError(_, bindings, _) | Self::PossiblyUnbound { bindings, .. } => {
                Some(bindings)
            }
            Self::MethodNotAvailable => None,
        };
        bindings.into_iter().flat_map(move |bindings| {
            bindings
                .deprecated_functions(db)
                .map(|(_, function)| function)
        })
    }

    pub(super) fn provenance(&self) -> Provenance<'db> {
        match self {
            Self::CallError(_, _, provenance) => *provenance,
            Self::PossiblyUnbound { .. } | Self::MethodNotAvailable => Provenance::Unknown,
        }
    }

    pub(super) fn with_provenance(self, provenance: Provenance<'db>) -> Self {
        match self {
            Self::CallError(kind, bindings, _) => Self::CallError(kind, bindings, provenance),
            Self::PossiblyUnbound { .. } | Self::MethodNotAvailable => self,
        }
    }

    pub(super) fn return_type(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<Type<'db>> {
        match self {
            Self::MethodNotAvailable | Self::CallError(CallErrorKind::NotCallable, _, _) => None,
            Self::CallError(_, bindings, _) => Some(bindings.return_type(db, env)),
            Self::PossiblyUnbound { bindings, .. } => Some(bindings.return_type(db, env)),
        }
    }

    pub(super) fn fallback_return_type(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Type<'db> {
        self.return_type(db, env).unwrap_or(Type::unknown())
    }
}

#[derive(Debug)]
pub(crate) enum CallBinOpError {
    /// The dunder attribute exists but it can't be called with the given arguments.
    ///
    /// This includes non-callable dunder attributes that are possibly unbound.
    CallError,

    NotSupported,
}

impl From<CallDunderError<'_>> for CallBinOpError {
    fn from(value: CallDunderError<'_>) -> Self {
        match value {
            CallDunderError::CallError(_, _, _) => Self::CallError,
            CallDunderError::MethodNotAvailable | CallDunderError::PossiblyUnbound { .. } => {
                CallBinOpError::NotSupported
            }
        }
    }
}
