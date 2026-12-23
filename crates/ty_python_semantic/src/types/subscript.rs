//! Inference for subscript expressions (e.g., `x[0]`, `list[int]`).

use crate::Db;
use crate::{Program, ProgramEnvironment};
use std::cell::OnceCell;
use std::fmt::{self, Display};

use compact_str::{CompactString, ToCompactString};
use ruff_db::diagnostic::Diagnostic;
use ruff_python_ast as ast;
use ruff_python_ast::helpers::TypeModifier;

use crate::subscript::{PyIndex, PySlice};
use crate::types::special_form::TypeQualifier;

use super::call::{Bindings, CallArguments, CallDunderError, CallErrorKind};
use super::class::KnownClass;
use super::class_base::ClassBase;
use super::context::InferContext;
use super::diagnostic::{
    INVALID_ARGUMENT_TYPE, INVALID_GENERIC_CLASS, NOT_CALLABLE, NOT_SUBSCRIPTABLE,
    POSSIBLY_MISSING_IMPLICIT_CALL, report_applications_not_evaluated, report_index_out_of_bounds,
    report_invalid_key_on_typed_dict, report_not_subscriptable, report_slice_step_size_zero,
    typed_dict_subscript_key_lint,
};
use super::function::FunctionType;
use super::infer::TypeContext;
use super::instance::SliceLiteral;
use super::special_form::SpecialFormType;
use super::{
    ClassLiteral, IntersectionBuilder, IntersectionType, KnownInstanceType, Type, TypeAliasType,
    TypeVarBoundOrConstraints, TypedDictType, UnionBuilder, UnsafeUnionType, todo_type,
};

/// basedpython: whether subscripting a value of type `ty` specializes it, so that its slice
/// holds type arguments, which inference reads as type expressions: a generic class, `tuple`,
/// `type`, a generic alias or a special form. a class that is not generic is subscripted
/// through its metaclass's `__getitem__` or its `__class_getitem__` — `Colour["Red"]` looks an
/// enum member up — and its slice is a value
pub(crate) fn specializes_on_subscript<'db>(db: &'db dyn Db, ty: Type<'db>) -> bool {
    match ty {
        Type::ClassLiteral(class) => {
            class.generic_context(db).is_some()
                || class.is_tuple(db)
                || class.is_known(db, KnownClass::Type)
        }
        Type::GenericAlias(_) | Type::SpecialForm(_) => true,
        Type::KnownInstance(instance) => match instance {
            KnownInstanceType::SubscriptedProtocol(_)
            | KnownInstanceType::SubscriptedGeneric(_)
            | KnownInstanceType::TypeAliasType(_)
            | KnownInstanceType::UnionType(_)
            | KnownInstanceType::Literal(_)
            | KnownInstanceType::Annotated(_)
            | KnownInstanceType::WrappedOptional(_)
            | KnownInstanceType::WrappedOptionalClass(_)
            | KnownInstanceType::TypeGenericAlias(_)
            | KnownInstanceType::Callable(_)
            | KnownInstanceType::LiteralStringAlias(_) => true,
            // an ordinary object the checker knows more about than its class says, `range(3)`
            // among them, or a type parameter, which nothing specializes
            KnownInstanceType::TypeVar(_)
            | KnownInstanceType::Deprecated(_)
            | KnownInstanceType::Field(_)
            | KnownInstanceType::ConstraintSet(_)
            | KnownInstanceType::ConstraintSetSolution(_)
            | KnownInstanceType::GenericContext(_)
            | KnownInstanceType::Specialization(_)
            | KnownInstanceType::NewType(_)
            | KnownInstanceType::Sentinel(_)
            | KnownInstanceType::NamedTupleSpec(_)
            | KnownInstanceType::FunctoolsPartial(_)
            | KnownInstanceType::Range(_)
            | KnownInstanceType::FunctoolsPartialCall(_)
            | KnownInstanceType::MethodWrapper(_) => false,
        },
        _ => false,
    }
}

/// basedpython: whether subscripting the class object `ty` at runtime calls something that
/// hands back other than a specialization, as a metaclass `__getitem__` or a `__class_getitem__`
/// of the class's own may. the checker reads `U[int]` of a generic `U` as a specialization all
/// the same, as every type checker does, so this only tells where a type read from `U` has to
/// be built without asking it
///
/// a stub writes the `__class_getitem__` of a class python subscripts as returning a
/// `types.GenericAlias`, which is one, or as returning `Any`, which says nothing, for a class
/// whose runtime is `classmethod(GenericAlias)`. nothing writes one at all behind a `dynamic`
/// metaclass or base, which says nothing either
pub(crate) fn subscript_calls_the_class<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> bool {
    let Type::ClassLiteral(class) = ty else {
        return false;
    };
    let specialization = KnownClass::GenericAlias.to_instance(db, env);
    let arguments = CallArguments::positional([Type::any()]);
    let returned = |bindings: Bindings<'db>| bindings.return_type(db, env);
    match ty.try_call_dunder(
        db,
        env,
        "__getitem__",
        arguments.clone(),
        TypeContext::default(),
    ) {
        Err(CallDunderError::MethodNotAvailable) => {}
        Err(_) => return true,
        Ok(bindings) => {
            let returned = returned(bindings);
            return !(returned.is_subtype_of(db, env, specialization)
                || (returned.is_dynamic() && written_on_the_metaclass(db, class).is_none()));
        }
    }
    match ty.try_call_dunder_on_class(
        db,
        env,
        "__class_getitem__",
        &arguments,
        TypeContext::default(),
    ) {
        Err(CallDunderError::MethodNotAvailable) => false,
        Err(_) => true,
        Ok(bindings) => {
            let returned = returned(bindings);
            !(returned.is_subtype_of(db, env, specialization)
                || (returned.is_dynamic() && written_in_a_stub_or_not_at_all(db, class)))
        }
    }
}

/// the first class in the mro of `class` that writes the method `name` in its body
fn class_writing<'db>(
    db: &'db dyn Db,
    class: ClassLiteral<'db>,
    name: &str,
) -> Option<ClassLiteral<'db>> {
    class.iter_mro(db).find_map(|base| {
        let ClassBase::Class(base) = base else {
            return None;
        };
        let literal = base.class_literal(db);
        let ClassLiteral::Static(static_literal) = literal else {
            return None;
        };
        ty_python_core::place_table(db, static_literal.body_scope(db))
            .symbol_by_name(name)
            .map(|_| literal)
    })
}

/// the class in the mro of the metaclass of `class` that writes a `__getitem__`
fn written_on_the_metaclass<'db>(
    db: &'db dyn Db,
    class: ClassLiteral<'db>,
) -> Option<ClassLiteral<'db>> {
    let metaclass = class.metaclass(db).as_class_literal()?;
    class_writing(db, metaclass, "__getitem__")
}

/// whether the `__class_getitem__` `class` has is written in a stub, or nowhere in its mro
fn written_in_a_stub_or_not_at_all<'db>(db: &'db dyn Db, class: ClassLiteral<'db>) -> bool {
    class_writing(db, class, "__class_getitem__")
        .is_none_or(|writer| writer.file(db).source_type(db).is_stub())
}

/// basedpython: whether subscripting a value of type `ty` gives a function type arguments it
/// keeps as runtime values: `f[int]`, and `obj.m[int]` for a method. a function that erases its
/// type arguments has the subscript stripped from the program, so nothing evaluates its slice
pub(crate) fn specializes_reified_function_on_subscript<'db>(
    db: &'db dyn Db,
    ty: Type<'db>,
) -> bool {
    let reifies = |function: FunctionType<'db>| {
        function.is_reified(db) || !function.forwarded_type_params(db).names.is_empty()
    };
    match ty {
        Type::FunctionLiteral(function) => reifies(function),
        Type::BoundMethod(bound_method) => bound_method
            .function(db)
            .is_some_and(|function| !bound_method.binds_classmethod(db) && reifies(function)),
        _ => false,
    }
}

/// basedpython: whether the type arguments subscripting a value of type `ty` are read as
/// deferred in a `.by` file, as an annotation is: a name in them may be one the module binds
/// only further on, and the transpiler writes it as the forward reference python reads lazily
///
/// a reified class keeps its type arguments as runtime values, which a forward reference
/// cannot stand in for, so its are read where they are written
pub(crate) fn defers_type_arguments<'db>(db: &'db dyn Db, ty: Type<'db>) -> bool {
    if !specializes_on_subscript(db, ty) {
        return false;
    }
    match ty {
        Type::ClassLiteral(class) => !class.generic_context(db).is_some_and(|context| {
            context
                .variables(db)
                .any(|typevar| typevar.is_reified_class_typevar(db))
        }),
        _ => true,
    }
}

/// basedpython: whether subscripting a value of type `ty` is a runtime
/// `__getitem__` call rather than a type specialization.
///
/// Only a value that is definitely an *instance* of something other than
/// `type` qualifies. A class object, alias, special form, or anything the
/// checker could not resolve keeps the specialization reading, which is what a
/// keyword subscript in an annotation (`A[T=int]`) needs — and the reading ty
/// itself takes for those.
pub(crate) fn is_runtime_subscript<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> bool {
    match ty {
        Type::Restricted(restricted) => is_runtime_subscript(db, env, restricted.value_type(db)),
        Type::Overlapping(overlapping) => {
            is_runtime_subscript(db, env, overlapping.value_type(db, env))
        }
        Type::TypeAlias(alias) => is_runtime_subscript(db, env, alias.value_type(db)),
        Type::Union(union) => union
            .elements(db)
            .iter()
            .all(|element| is_runtime_subscript(db, env, *element)),
        Type::NominalInstance(_)
        | Type::ProtocolInstance(_)
        | Type::TypedDict(_)
        | Type::NewTypeInstance(_)
        | Type::LiteralValue(_) => {
            !ty.is_assignable_to(db, env, KnownClass::Type.to_instance(db, env))
        }
        _ => false,
    }
}

/// The kind of subscriptable type that had an out-of-bounds index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SubscriptKind {
    Tuple,
    String,
    BytesLiteral,
}

impl SubscriptKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Tuple => "tuple",
            Self::String => "string",
            Self::BytesLiteral => "bytes literal",
        }
    }
}

impl Display for SubscriptKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A dunder method used for subscripting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum DunderMethod {
    GetItem,
    ClassGetItem,
}

impl Display for DunderMethod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl DunderMethod {
    const fn as_str(self) -> &'static str {
        match self {
            Self::GetItem => "__getitem__",
            Self::ClassGetItem => "__class_getitem__",
        }
    }

    fn call<'db>(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        value_ty: Type<'db>,
        slice_ty: Type<'db>,
        tcx: TypeContext<'db>,
    ) -> Option<Result<Type<'db>, SubscriptError<'db>>> {
        // The same receiver and key types recur across subscript expressions. Only the return
        // type and the callable's type are needed after overload resolution.
        #[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
        enum Outcome<'db> {
            Returned(Type<'db>),
            PossiblyUnbound(Type<'db>),
            NotEvaluated {
                return_ty: Type<'db>,
                reasons: Box<[String]>,
            },
            Invalid {
                return_ty: Type<'db>,
                callable_ty: Type<'db>,
                kind: CallErrorKind,
            },
        }

        #[salsa::tracked(returns(ref), cycle_initial=|_, _, _, _, _, _, _, _| None, heap_size=ruff_memory_usage::heap_size)]
        fn call_subscript_method<'db>(
            db: &'db dyn Db,
            program: Program<'db>,
            method: DunderMethod,
            value_ty: Type<'db>,
            slice_ty: Type<'db>,
            tcx: TypeContext<'db>,
        ) -> Option<Outcome<'db>> {
            let env = ProgramEnvironment::from_program(program);
            let arguments = CallArguments::positional([slice_ty]);
            let call = match method {
                DunderMethod::GetItem => {
                    value_ty.try_call_dunder(db, &env, method.as_str(), arguments, tcx)
                }
                DunderMethod::ClassGetItem => {
                    value_ty.try_call_dunder_on_class(db, &env, method.as_str(), &arguments, tcx)
                }
            };
            match call {
                Ok(bindings) => Some(Outcome::Returned(bindings.return_type(db, &env))),
                Err(CallDunderError::PossiblyUnbound { bindings, .. }) => {
                    Some(Outcome::PossiblyUnbound(bindings.return_type(db, &env)))
                }
                Err(CallDunderError::CallError(kind, bindings, _)) => {
                    let return_ty = bindings.return_type(db, &env);
                    Some(match bindings.only_applications_not_evaluated(db) {
                        Some(reasons) => Outcome::NotEvaluated { return_ty, reasons },
                        None => Outcome::Invalid {
                            return_ty,
                            callable_ty: bindings.callable_type(),
                            kind,
                        },
                    })
                }
                Err(CallDunderError::MethodNotAvailable) => None,
            }
        }

        let outcome =
            call_subscript_method(db, env.program(db), self, value_ty, slice_ty, tcx).as_ref()?;
        Some(match *outcome {
            Outcome::Returned(ty) => Ok(ty),
            Outcome::PossiblyUnbound(ty) => Err(SubscriptError::new(
                ty,
                SubscriptErrorKind::DunderPossiblyUnbound {
                    method: self,
                    value_ty,
                },
            )),
            Outcome::NotEvaluated {
                return_ty,
                ref reasons,
            } => Err(SubscriptError::new(
                return_ty,
                SubscriptErrorKind::ApplicationNotEvaluated {
                    reasons: reasons.clone(),
                },
            )),
            Outcome::Invalid {
                return_ty,
                callable_ty,
                kind,
            } => Err(SubscriptError::new(
                return_ty,
                SubscriptErrorKind::DunderCallError {
                    method: self,
                    value_ty,
                    slice_ty,
                    kind,
                    callable_ty,
                },
            )),
        })
    }
}

/// The origin of a legacy generic subscription (`Generic` or `Protocol`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LegacyGenericOrigin {
    Generic,
    Protocol,
}

impl Display for LegacyGenericOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Generic => "Generic",
            Self::Protocol => "Protocol",
        })
    }
}

/// The full type shared by diagnostics for individual alternatives of a subscript.
pub(super) struct SubscriptedType<'db> {
    pub(super) ty: Type<'db>,
    display: OnceCell<String>,
}

impl<'db> SubscriptedType<'db> {
    pub(super) fn new(ty: Type<'db>) -> Self {
        Self {
            ty,
            display: OnceCell::new(),
        }
    }

    /// Format the full type on the first error and reuse it for other failing members.
    pub(super) fn display(&self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> &str {
        self.display
            .get_or_init(|| self.ty.display(db, env).to_string())
    }

    pub(super) fn add_note(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        diagnostic: &mut Diagnostic,
    ) {
        diagnostic.info(format_args!(
            "The full type of the subscripted object is `{}`",
            self.display(db, env)
        ));
    }
}

#[derive(Debug)]
pub(crate) struct SubscriptError<'db> {
    result_ty: Type<'db>,
    errors: Vec<SubscriptErrorKind<'db>>,
}

#[derive(Debug)]
pub(crate) enum SubscriptErrorKind<'db> {
    /// An index is out of bounds for a literal tuple/string/bytes subscript.
    IndexOutOfBounds {
        kind: SubscriptKind,
        tuple_ty: Type<'db>,
        length: Box<str>,
        index: i64,
    },
    /// A slice literal used a step size of zero.
    SliceStepSizeZero,
    /// A non-generic PEP 695 type alias was subscripted.
    NonGenericTypeAlias { alias: TypeAliasType<'db> },
    /// A non-generic subclass of a generic class was subscripted.
    NonGenericClass { class: ClassLiteral<'db> },
    /// `__getitem__` or `__class_getitem__` exists but is possibly unbound.
    DunderPossiblyUnbound {
        method: DunderMethod,
        value_ty: Type<'db>,
    },
    /// `__getitem__` or `__class_getitem__` exists but can't be called with the given arguments.
    DunderCallError {
        method: DunderMethod,
        value_ty: Type<'db>,
        slice_ty: Type<'db>,
        kind: CallErrorKind,
        callable_ty: Type<'db>,
    },
    /// basedpython: the dunder takes the key, but applications of a `type def` in its signature
    /// could not be evaluated.
    ApplicationNotEvaluated { reasons: Box<[String]> },
    /// A `TypedDict` was subscripted with an invalid key.
    InvalidTypedDictKey {
        typed_dict: TypedDictType<'db>,
        slice_ty: Type<'db>,
        full_object_ty: Option<Type<'db>>,
    },
    /// The type does not support subscripting via the expected dunder.
    NotSubscriptable {
        value_ty: Type<'db>,
        method: DunderMethod,
    },
    /// basedpython: a keyword subscript (`x[a, z=1]`) whose `__getitem__` does
    /// not accept those arguments. Reported through the call's own binding
    /// diagnostics, which name the parameter at fault — the index-shaped
    /// wording of [`Self::DunderCallError`] cannot.
    KeywordSubscriptCallError { bindings: Box<Bindings<'db>> },
    /// An invalid argument was provided to `Generic` or `Protocol`.
    InvalidLegacyGenericArgument {
        origin: LegacyGenericOrigin,
        argument_ty: Type<'db>,
    },
    /// A duplicate typevar was provided to `Generic` or `Protocol`.
    DuplicateTypevar {
        origin: LegacyGenericOrigin,
        typevar_name: &'db str,
    },
    /// A `TypeVarTuple` was provided to `Generic` or `Protocol` without being unpacked.
    TypeVarTupleNotUnpacked { origin: LegacyGenericOrigin },
    /// More than one `TypeVarTuple` was provided to `Generic` or `Protocol`.
    MultipleTypeVarTuples { origin: LegacyGenericOrigin },
}

impl<'db> SubscriptError<'db> {
    pub(crate) fn new(result_ty: Type<'db>, error: SubscriptErrorKind<'db>) -> Self {
        Self {
            result_ty,
            errors: vec![error],
        }
    }

    fn with_errors(result_ty: Type<'db>, errors: Vec<SubscriptErrorKind<'db>>) -> Self {
        Self { result_ty, errors }
    }

    pub(crate) fn result_type(&self) -> Type<'db> {
        self.result_ty
    }

    fn into_errors(self) -> Vec<SubscriptErrorKind<'db>> {
        self.errors
    }

    /// Returns `true` if any error indicates the subscript method was available.
    fn any_method_available(&self) -> bool {
        self.errors.iter().any(SubscriptErrorKind::method_available)
    }

    pub(crate) fn report_diagnostics(
        &self,
        context: &InferContext<'db, '_>,
        subscript: &ast::ExprSubscript,
    ) {
        let mut cached_receiver = None;
        for error in &self.errors {
            error.report_diagnostic(context, subscript, &mut cached_receiver);
        }
    }
}

impl<'db> SubscriptErrorKind<'db> {
    fn with_full_object_ty(self, full_object_ty: Type<'db>) -> Self {
        match self {
            Self::InvalidTypedDictKey {
                typed_dict,
                slice_ty,
                ..
            } => Self::InvalidTypedDictKey {
                typed_dict,
                slice_ty,
                full_object_ty: Some(full_object_ty),
            },
            other => other,
        }
    }

    fn report_diagnostic(
        &self,
        context: &InferContext<'db, '_>,
        subscript: &ast::ExprSubscript,
        cached_receiver: &mut Option<SubscriptedType<'db>>,
    ) {
        let value_node = subscript.value.as_ref();
        let slice_node = subscript.slice.as_ref();
        let db = context.db();
        let env = context.program_environment();
        match self {
            Self::IndexOutOfBounds {
                kind,
                tuple_ty,
                length,
                index,
            } => {
                report_index_out_of_bounds(
                    context,
                    kind.as_str(),
                    value_node.into(),
                    *tuple_ty,
                    length,
                    *index,
                );
            }
            Self::SliceStepSizeZero => {
                report_slice_step_size_zero(context, value_node.into());
            }
            Self::NonGenericTypeAlias { alias } => {
                if let Some(builder) = context.report_lint(&NOT_SUBSCRIPTABLE, subscript) {
                    let mut diagnostic = builder.into_diagnostic(format_args!(
                        "Cannot subscript non-generic type alias `{}`",
                        alias.name(db)
                    ));
                    let value_type = alias.raw_value_type(db);
                    if value_type.is_specialized_generic(db) {
                        diagnostic.annotate(context.secondary(&*subscript.value).message(
                            format_args!(
                                "Alias to `{}`, which is already specialized",
                                value_type.display(db, env)
                            ),
                        ));
                    }
                }
            }
            Self::NonGenericClass { class } => {
                if let Some(builder) = context.report_lint(&NOT_SUBSCRIPTABLE, subscript) {
                    builder.into_diagnostic(format_args!(
                        "Cannot specialize non-generic class `{}`",
                        class.name(db)
                    ));
                }
            }
            Self::DunderPossiblyUnbound { method, value_ty } => {
                if let Some(builder) =
                    context.report_lint(&POSSIBLY_MISSING_IMPLICIT_CALL, value_node)
                {
                    builder.into_diagnostic(format_args!(
                        "Method `{method}` of type `{}` may be missing",
                        value_ty.display(db, env),
                    ));
                }
            }
            Self::DunderCallError {
                method,
                value_ty,
                slice_ty,
                kind,
                callable_ty,
            } => match kind {
                CallErrorKind::NotCallable => {
                    if let Some(builder) = context.report_lint(&NOT_CALLABLE, value_node) {
                        builder.into_diagnostic(format_args!(
                            "Method `{method}` of type `{}` is not callable \
                            on object of type `{}`",
                            callable_ty.display(db, env),
                            value_ty.display(db, env),
                        ));
                    }
                }
                CallErrorKind::BindingError => {
                    if let Some(typed_dict) = value_ty.as_typed_dict() {
                        report_invalid_key_on_typed_dict(
                            context,
                            value_node.into(),
                            slice_node.into(),
                            typed_dict,
                            None,
                            *slice_ty,
                            typed_dict_subscript_key_lint(context, *slice_ty),
                        );
                    } else if let Some(builder) =
                        context.report_lint(&INVALID_ARGUMENT_TYPE, value_node)
                    {
                        builder.into_diagnostic(format_args!(
                            "Method `{method}` of type `{}` cannot be called \
                            with key of type `{}` on object of type `{}`",
                            callable_ty.display(db, env),
                            slice_ty.display(db, env),
                            value_ty.display(db, env),
                        ));
                    }
                }
                CallErrorKind::PossiblyNotCallable => {
                    if let Some(builder) = context.report_lint(&NOT_CALLABLE, value_node) {
                        builder.into_diagnostic(format_args!(
                            "Method `{method}` of type `{}` may not be callable \
                            on object of type `{}`",
                            callable_ty.display(db, env),
                            value_ty.display(db, env),
                        ));
                    }
                }
            },
            Self::ApplicationNotEvaluated { reasons } => {
                report_applications_not_evaluated(context, subscript, reasons);
            }
            Self::InvalidTypedDictKey {
                typed_dict,
                slice_ty,
                full_object_ty,
            } => {
                // Several members of a union can reject the same key. Share the
                // formatted union across their diagnostics for this subscript.
                if cached_receiver.as_ref().map(|receiver| receiver.ty) != *full_object_ty {
                    *cached_receiver = full_object_ty.map(SubscriptedType::new);
                }
                report_invalid_key_on_typed_dict(
                    context,
                    value_node.into(),
                    slice_node.into(),
                    *typed_dict,
                    cached_receiver.as_ref(),
                    *slice_ty,
                    typed_dict_subscript_key_lint(context, *slice_ty),
                );
            }
            Self::NotSubscriptable { value_ty, method } => {
                report_not_subscriptable(context, subscript, *value_ty, method.as_str());
            }
            Self::KeywordSubscriptCallError { bindings } => {
                bindings.report_diagnostics(context, subscript.into());
            }
            Self::InvalidLegacyGenericArgument {
                origin,
                argument_ty,
            } => {
                if let Some(builder) = context.report_lint(&INVALID_ARGUMENT_TYPE, value_node) {
                    builder.into_diagnostic(format_args!(
                        "`{}` is not a valid argument to `{origin}`",
                        argument_ty.display(db, env),
                    ));
                }
            }
            Self::DuplicateTypevar {
                origin,
                typevar_name,
            } => {
                if let Some(builder) = context.report_lint(&INVALID_GENERIC_CLASS, subscript) {
                    builder.into_diagnostic(format_args!(
                        "Type parameter `{typevar_name}` cannot appear multiple times \
                        in `{origin}` subscription",
                    ));
                }
            }
            Self::TypeVarTupleNotUnpacked { origin } => {
                if let Some(builder) = context.report_lint(&INVALID_GENERIC_CLASS, subscript) {
                    builder.into_diagnostic(format_args!(
                        "`TypeVarTuple` must be unpacked with `*` or `Unpack[]` when \
                        used as an argument to `{origin}`",
                    ));
                }
            }
            Self::MultipleTypeVarTuples { origin } => {
                if let Some(builder) = context.report_lint(&INVALID_GENERIC_CLASS, subscript) {
                    builder.into_diagnostic(format_args!(
                        "Only one `TypeVarTuple` parameter is allowed \
                        in a `{origin}` subscription",
                    ));
                }
            }
        }
    }

    /// Returns `true` if this error indicates the subscript method was available
    /// (even if the call failed). Returns `false` for `NotSubscriptable` errors.
    fn method_available(&self) -> bool {
        !matches!(self, Self::NotSubscriptable { .. })
    }
}

/// Preserve a constrained type variable when each alternative's result matches that constraint.
fn map_subscript_alternatives<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    full_object_ty: Type<'db>,
    alternatives: impl IntoIterator<Item = Type<'db>>,
    mut map_fn: impl FnMut(Type<'db>) -> Result<Type<'db>, SubscriptError<'db>>,
) -> Result<Type<'db>, SubscriptError<'db>> {
    let mut builder = UnionBuilder::new(db, env);
    let mut errors = Vec::new();
    let mut preserves_typevar = matches!(full_object_ty, Type::TypeVar(_));

    for element in alternatives {
        match map_fn(element) {
            Ok(result) => {
                if preserves_typevar {
                    preserves_typevar = result.is_equivalent_to(db, env, element);
                }
                builder = builder.add(result);
            }
            Err(error) => {
                builder = builder.add(error.result_type());
                errors.extend(
                    error
                        .into_errors()
                        .into_iter()
                        .map(|error| error.with_full_object_ty(full_object_ty)),
                );
            }
        }
    }

    if let Type::Union(union) = full_object_ty {
        builder = builder.or_recursively_defined(union.recursively_defined(db));
    }
    if errors.is_empty() {
        Ok(if preserves_typevar {
            full_object_ty
        } else {
            builder.build()
        })
    } else {
        Err(SubscriptError::with_errors(builder.build(), errors))
    }
}

fn map_intersection_subscript<'db, F>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    intersection: IntersectionType<'db>,
    map_fn: F,
) -> Result<Type<'db>, SubscriptError<'db>>
where
    F: FnMut(Type<'db>) -> Result<Type<'db>, SubscriptError<'db>>,
{
    if let Some(alternatives) = intersection.finite_alternative_union(db, env) {
        let mut map_fn = map_fn;
        return map_fn(alternatives);
    }

    // Use `positive_elements_or_object` to ensure we always have at least one element.
    // An intersection with only negative elements (e.g., `~int & ~str`) is implicitly
    // `object & ~int & ~str`, so we fall back to `object`.
    map_any_element_subscript(
        db,
        intersection.positive_elements_or_object(db),
        Type::Intersection(intersection),
        |db, results| {
            results
                .into_iter()
                .fold(IntersectionBuilder::new(db, env), |builder, result| {
                    builder.add_positive(result)
                })
                .build()
        },
        map_fn,
    )
}

fn map_unsafe_union_subscript<'db, F>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    unsafe_union: UnsafeUnionType<'db>,
    map_fn: F,
) -> Result<Type<'db>, SubscriptError<'db>>
where
    F: FnMut(Type<'db>) -> Result<Type<'db>, SubscriptError<'db>>,
{
    map_any_element_subscript(
        db,
        unsafe_union.elements(db).iter().copied(),
        Type::UnsafeUnion(unsafe_union),
        |db, elements| UnsafeUnionType::from_inferred_elements(db, env, elements),
        map_fn,
    )
}

/// Subscript a type whose elements are alternatives of which only one need succeed: the positive
/// elements of an intersection, or the materializations of an unsafe union.
fn map_any_element_subscript<'db, E, C, F>(
    db: &'db dyn Db,
    elements: E,
    full_object_ty: Type<'db>,
    combine: C,
    mut map_fn: F,
) -> Result<Type<'db>, SubscriptError<'db>>
where
    E: IntoIterator<Item = Type<'db>>,
    C: Fn(&'db dyn Db, Vec<Type<'db>>) -> Type<'db>,
    F: FnMut(Type<'db>) -> Result<Type<'db>, SubscriptError<'db>>,
{
    let mut results = Vec::new();
    let mut errors = Vec::new();

    for element in elements {
        match map_fn(element) {
            Ok(result) => results.push(result),
            Err(error) => errors.push(error),
        }
    }

    // If any element succeeded, return the combination of the successful results.
    if !results.is_empty() {
        return Ok(combine(db, results));
    }

    // All elements failed. Check if any element has the method available
    // (even if the call failed). If so, filter out `NotSubscriptable` errors
    // for elements that lack the method.
    let any_has_method = errors.iter().any(SubscriptError::any_method_available);

    let mut result_types = Vec::new();
    let mut collected_errors = Vec::new();

    for error in errors {
        if !any_has_method || error.any_method_available() {
            result_types.push(error.result_type());
            let error_iter = error.into_errors().into_iter();
            if any_has_method {
                collected_errors.extend(
                    error_iter
                        .filter(SubscriptErrorKind::method_available)
                        .map(|error| error.with_full_object_ty(full_object_ty)),
                );
            } else {
                collected_errors
                    .extend(error_iter.map(|error| error.with_full_object_ty(full_object_ty)));
            }
        }
    }

    Err(SubscriptError::with_errors(
        combine(db, result_types),
        collected_errors,
    ))
}

// On a closed `TypedDict`, a successful lookup with an arbitrary string must return one of the
// declared value types. Recover with their union after reporting the invalid subscript. Other
// invalid keys recover with `Unknown`. Synthesized `__getitem__` overloads cannot express both
// the error and its recovery type.
fn typed_dict_subscript<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    typed_dict: TypedDictType<'db>,
    slice_ty: Type<'db>,
) -> Result<Type<'db>, SubscriptError<'db>> {
    if let Some(fallback) = slice_ty.materialized_divergent_fallback() {
        return typed_dict_subscript(db, env, typed_dict, fallback);
    }

    if slice_ty.is_dynamic() {
        return Ok(Type::unknown());
    }

    let Some(key) = slice_ty
        .as_string_literal()
        .map(|literal| literal.value(db))
    else {
        if typed_dict.explicit_extra_items(db).is_some()
            && slice_ty.is_assignable_to(db, env, KnownClass::Str.to_instance(db, env))
        {
            return Ok(typed_dict.value_type(db, env));
        }
        let result_ty = if typed_dict.openness(db).is_closed()
            && slice_ty.is_assignable_to(db, env, KnownClass::Str.to_instance(db, env))
        {
            typed_dict.value_type(db, env)
        } else {
            Type::unknown()
        };
        return Err(SubscriptError::new(
            result_ty,
            SubscriptErrorKind::InvalidTypedDictKey {
                typed_dict,
                slice_ty,
                full_object_ty: None,
            },
        ));
    };

    typed_dict.item(db, key).map_or_else(
        || {
            Err(SubscriptError::new(
                Type::unknown(),
                SubscriptErrorKind::InvalidTypedDictKey {
                    typed_dict,
                    slice_ty,
                    full_object_ty: None,
                },
            ))
        },
        |field| Ok(field.declared_ty),
    )
}

impl<'db> Type<'db> {
    /// basedpython: whether no runtime value of this type can be subscripted, whatever it is
    /// subscripted with. that takes a type whose runtime class is known exactly, so that the
    /// checker's lookup of the subscript dunders is the runtime's, and the checker's own "not
    /// subscriptable" answer for it. a value of any other type may be of a subclass that defines
    /// one
    pub(crate) fn is_never_subscriptable(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> bool {
        self.runtime_class_is_exact(db, env)
            && matches!(
                self.subscript(db, env, Type::unknown(), ast::ExprContext::Load, TypeContext::default()),
                Err(error) if !error.any_method_available()
            )
    }

    /// basedpython: whether every runtime value of this type is an instance of one class exactly,
    /// or, for a class object, is one class exactly, whose metaclass is then known exactly too: a
    /// literal, a function, an instance of a `@final` class or a `final A`, a class literal and
    /// `type[A]` of a `@final` class
    fn runtime_class_is_exact(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> bool {
        match self {
            Type::LiteralValue(_) | Type::FunctionLiteral(_) | Type::ClassLiteral(_) => true,
            Type::NominalInstance(_) => self.nominal_class_is_exact(db, env),
            Type::Restricted(restricted) => {
                restricted.modifier(db) == TypeModifier::Final
                    && matches!(restricted.value_type(db), Type::NominalInstance(_))
            }
            Type::SubclassOf(subclass_of) => subclass_of
                .subclass_of()
                .into_class(db, env)
                .is_some_and(|class| class.is_final(db)),
            _ => false,
        }
    }

    pub(super) fn subscript(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        slice_ty: Type<'db>,
        expr_context: ast::ExprContext,
        tcx: TypeContext<'db>,
    ) -> Result<Type<'db>, SubscriptError<'db>> {
        if let Some(fallback) = self.materialized_divergent_fallback() {
            return fallback.subscript(db, env, slice_ty, expr_context, tcx);
        }

        if let Some(fallback) = slice_ty.materialized_divergent_fallback() {
            return self.subscript(db, env, fallback, expr_context, tcx);
        }

        let value_ty = self;

        let inferred = match (value_ty, slice_ty) {
            (Type::RecursiveVar(_), _) | (_, Type::RecursiveVar(_)) => {
                unreachable!("semantic operation on an unbound recursive variable")
            }
            (Type::Dynamic(_) | Type::Divergent(_) | Type::Never, _) => Some(Ok(value_ty)),

            (Type::Recursive(recursive), _) => Some(
                recursive
                    .unfold(db, env)
                    .map(|unfolded| unfolded.subscript(db, env, slice_ty, expr_context, tcx))
                    .unwrap_or(Ok(value_ty)),
            ),

            (_, Type::Recursive(recursive)) => Some(
                recursive
                    .unfold(db, env)
                    .map(|unfolded| value_ty.subscript(db, env, unfolded, expr_context, tcx))
                    .unwrap_or(Ok(value_ty)),
            ),

            (Type::Overlapping(overlapping), _) => Some(overlapping.value_type(db, env).subscript(
                db,
                env,
                slice_ty,
                expr_context,
                tcx,
            )),

            (Type::Restricted(restricted), _) => {
                Some(
                    restricted
                        .value_type(db)
                        .subscript(db, env, slice_ty, expr_context, tcx),
                )
            }

            (Type::Deferred(deferred), _) => {
                Some(
                    deferred
                        .reduced(db, env)
                        .subscript(db, env, slice_ty, expr_context, tcx),
                )
            }

            (Type::TypeAlias(alias), _) => {
                Some(
                    alias
                        .value_type(db)
                        .subscript(db, env, slice_ty, expr_context, tcx),
                )
            }

            (_, Type::TypeAlias(alias)) => {
                Some(value_ty.subscript(db, env, alias.value_type(db), expr_context, tcx))
            }

            // Expand overlapping alternatives before collecting their subscript errors.
            (Type::Union(union), _) if union.has_aliases(db) => Some(
                union
                    .expand_aliases(db, env)
                    .subscript(db, env, slice_ty, expr_context, tcx),
            ),

            (_, Type::Union(union)) if union.has_aliases(db) => {
                Some(value_ty.subscript(db, env, union.expand_aliases(db, env), expr_context, tcx))
            }

            (Type::Union(union), _) => Some(map_subscript_alternatives(
                db,
                env,
                value_ty,
                union.elements(db).iter().copied(),
                |element| element.subscript(db, env, slice_ty, expr_context, tcx),
            )),

            (_, Type::Union(union)) => Some(map_subscript_alternatives(
                db,
                env,
                slice_ty,
                union.elements(db).iter().copied(),
                |element| value_ty.subscript(db, env, element, expr_context, tcx),
            )),

            (Type::EnumComplement(complement), _) => {
                Some(complement.remaining_literal_union(db, env).subscript(
                    db,
                    env,
                    slice_ty,
                    expr_context,
                    tcx,
                ))
            }

            (_, Type::EnumComplement(complement)) => Some(value_ty.subscript(
                db,
                env,
                complement.remaining_literal_union(db, env),
                expr_context,
                tcx,
            )),

            (Type::Intersection(intersection), _) => Some(map_intersection_subscript(
                db,
                env,
                intersection,
                |element| element.subscript(db, env, slice_ty, expr_context, tcx),
            )),

            (_, Type::Intersection(intersection)) => Some(map_intersection_subscript(
                db,
                env,
                intersection,
                |element| value_ty.subscript(db, env, element, expr_context, tcx),
            )),

            (Type::UnsafeUnion(unsafe_union), _) => Some(map_unsafe_union_subscript(
                db,
                env,
                unsafe_union,
                |element| element.subscript(db, env, slice_ty, expr_context, tcx),
            )),

            (_, Type::UnsafeUnion(unsafe_union)) => Some(map_unsafe_union_subscript(
                db,
                env,
                unsafe_union,
                |element| value_ty.subscript(db, env, element, expr_context, tcx),
            )),

            (Type::TypeVar(typevar), _)
                if let Some(TypeVarBoundOrConstraints::Constraints(constraints)) =
                    typevar.typevar(db).bound_or_constraints(db, env) =>
            {
                Some(map_subscript_alternatives(
                    db,
                    env,
                    value_ty,
                    constraints.elements(db).iter().copied(),
                    |constraint| constraint.subscript(db, env, slice_ty, expr_context, tcx),
                ))
            }

            // Ex) Given `person["name"]`, return `str`
            (Type::TypedDict(typed_dict), _) if expr_context != ast::ExprContext::Store => {
                Some(typed_dict_subscript(db, env, typed_dict, slice_ty))
            }

            (
                Type::NominalInstance(maybe_sequence_nominal),
                Type::NominalInstance(maybe_slice_nominal),
            ) if matches!(
                maybe_sequence_nominal.known_class(db),
                Some(
                    KnownClass::List
                        | KnownClass::Tuple
                        | KnownClass::Str
                        | KnownClass::Bytes
                        | KnownClass::Bytearray
                        | KnownClass::Range
                        | KnownClass::Memoryview
                )
            ) && let Some(SliceLiteral { step: Some(0), .. }) =
                maybe_slice_nominal.slice_literal(db) =>
            {
                Some(Err(SubscriptError::new(
                    value_ty,
                    SubscriptErrorKind::SliceStepSizeZero,
                )))
            }

            // Ex) Given `("a", "b", "c", "d")[1]`, return `"b"`
            (Type::NominalInstance(nominal), Type::LiteralValue(literal))
                if let Some(i64_int) = literal.as_int()
                    && let Some(tuple) = nominal.tuple_spec(db, env)
                    && let Ok(i32_int) = i32::try_from(i64_int) =>
            {
                let result = tuple.py_index(db, env, i32_int).map_err(|_| {
                    SubscriptError::new(
                        Type::unknown(),
                        SubscriptErrorKind::IndexOutOfBounds {
                            kind: SubscriptKind::Tuple,
                            tuple_ty: value_ty,
                            length: tuple.len().display_minimum().into(),
                            index: i64_int,
                        },
                    )
                });

                Some(result)
            }

            // Ex) Given `("a", 1, Null)[0:2]`, return `("a", 1)`
            (value_ty, Type::NominalInstance(maybe_slice_nominal))
                if let Some(SliceLiteral { start, stop, step }) =
                    maybe_slice_nominal.slice_literal(db)
                    && let Some(tuple) = match value_ty {
                        Type::NewTypeInstance(newtype) => newtype.concrete_base_type(db),
                        _ => value_ty,
                    }
                    .tuple_instance_spec(db, env) =>
            {
                Some(
                    tuple
                        .py_slice_type(db, env, start, stop, step)
                        .map_err(|_| {
                            SubscriptError::new(
                                Type::unknown(),
                                SubscriptErrorKind::SliceStepSizeZero,
                            )
                        }),
                )
            }

            // Ex) Given `"value"[1]`, return `"a"`
            (Type::LiteralValue(lhs_literal), Type::LiteralValue(rhs_literal))
                if let Some(literal_ty) = lhs_literal.as_string()
                    && let Some(i64_int) = rhs_literal.as_int()
                    && let Ok(i32_int) = i32::try_from(i64_int) =>
            {
                let literal_value = literal_ty.value(db);

                let result = match (&mut literal_value.chars()).py_index(db, env, i32_int) {
                    Ok(ch) => Ok(Type::string_literal(db, ch.to_compact_string())),
                    Err(_) => Err(SubscriptError::new(
                        Type::unknown(),
                        SubscriptErrorKind::IndexOutOfBounds {
                            kind: SubscriptKind::String,
                            tuple_ty: value_ty,
                            length: literal_value.chars().count().to_string().into(),
                            index: i64_int,
                        },
                    )),
                };

                Some(result)
            }

            // Ex) Given `"value"[1:3]`, return `"al"`
            (Type::LiteralValue(literal), Type::NominalInstance(nominal))
                if let Some(literal_ty) = literal.as_string()
                    && let Some(SliceLiteral { start, stop, step }) = nominal.slice_literal(db) =>
            {
                let literal_value = literal_ty.value(db);
                let chars: Vec<_> = literal_value.chars().collect();

                let result = match chars.py_slice(db, start, stop, step) {
                    Ok(new_chars) => {
                        let literal = new_chars.collect::<CompactString>();
                        Ok(Type::string_literal(db, literal))
                    }
                    Err(_) => Err(SubscriptError::new(
                        Type::unknown(),
                        SubscriptErrorKind::SliceStepSizeZero,
                    )),
                };

                Some(result)
            }

            (Type::LiteralValue(lhs_literal), Type::LiteralValue(rhs_literal))
                if lhs_literal.is_literal_string()
                    && (rhs_literal.is_int() || rhs_literal.is_bool()) =>
            {
                Some(Ok(Type::literal_string()))
            }

            (Type::LiteralValue(literal), Type::NominalInstance(nominal))
                if literal.is_literal_string() && nominal.slice_literal(db).is_some() =>
            {
                Some(Ok(Type::literal_string()))
            }

            // Ex) Given `b"value"[1]`, return `97` (i.e., `ord(b"a")`)
            (Type::LiteralValue(lhs_literal), Type::LiteralValue(rhs_literal))
                if let Some(literal_ty) = lhs_literal.as_bytes()
                    && let Some(i64_int) = rhs_literal.as_int()
                    && let Ok(i32_int) = i32::try_from(i64_int) =>
            {
                let literal_value = literal_ty.value(db);

                let result = match literal_value.py_index(db, env, i32_int) {
                    Ok(byte) => Ok(Type::int_literal((*byte).into())),
                    Err(_) => Err(SubscriptError::new(
                        Type::unknown(),
                        SubscriptErrorKind::IndexOutOfBounds {
                            kind: SubscriptKind::BytesLiteral,
                            tuple_ty: value_ty,
                            length: literal_value.len().to_string().into(),
                            index: i64_int,
                        },
                    )),
                };

                Some(result)
            }

            // Ex) Given `b"value"[1:3]`, return `b"al"`
            (Type::LiteralValue(literal), Type::NominalInstance(nominal))
                if let Some(literal_ty) = literal.as_bytes()
                    && let Some(SliceLiteral { start, stop, step }) = nominal.slice_literal(db) =>
            {
                let literal_value = literal_ty.value(db);

                let result = match literal_value.py_slice(db, start, stop, step) {
                    Ok(new_bytes) => {
                        let new_bytes = new_bytes.collect::<Vec<u8>>();
                        Ok(Type::bytes_literal(db, &new_bytes))
                    }
                    Err(_) => Err(SubscriptError::new(
                        Type::unknown(),
                        SubscriptErrorKind::SliceStepSizeZero,
                    )),
                };

                Some(result)
            }

            // Ex) Given `"value"[True]`, return `"a"`
            (Type::LiteralValue(lhs_literal), Type::LiteralValue(rhs_literal))
                if (lhs_literal.is_string() || lhs_literal.is_bytes())
                    && let Some(bool) = rhs_literal.as_bool() =>
            {
                Some(value_ty.subscript(
                    db,
                    env,
                    Type::int_literal(i64::from(bool)),
                    expr_context,
                    tcx,
                ))
            }

            (Type::NominalInstance(nominal), Type::LiteralValue(literal))
                if let Some(bool) = literal.as_bool()
                    && nominal.tuple_spec(db, env).is_some() =>
            {
                Some(value_ty.subscript(
                    db,
                    env,
                    Type::int_literal(i64::from(bool)),
                    expr_context,
                    tcx,
                ))
            }

            (Type::KnownInstance(KnownInstanceType::SubscriptedProtocol(_)), _) => {
                // TODO: emit a diagnostic
                Some(Ok(todo_type!("doubly-specialized typing.Protocol")))
            }

            (Type::KnownInstance(KnownInstanceType::TypeAliasType(alias)), _)
                if alias.generic_context(db).is_none() =>
            {
                debug_assert!(alias.specialization(db).is_none());
                Some(Err(SubscriptError::new(
                    Type::unknown(),
                    SubscriptErrorKind::NonGenericTypeAlias { alias },
                )))
            }

            (Type::KnownInstance(KnownInstanceType::SubscriptedGeneric(_)), _) => {
                // TODO: emit a diagnostic
                Some(Ok(todo_type!("doubly-specialized typing.Generic")))
            }

            (Type::SpecialForm(SpecialFormType::Unpack), _) => {
                // TODO: Emit an invalid-type-form diagnostic for runtime subscripting of `Unpack`.
                Some(Ok(Type::unknown()))
            }

            (Type::SpecialForm(SpecialFormType::TypeQualifier(TypeQualifier::InitVar)), _) => {
                // Subscripting `InitVar` gives you (bizarrely) an instance of `InitVar`,
                // which isn't representable in our model because we don't recognise there as being
                // an `InitVar` class at all. This doesn't really matter that much, so just infer `Any` here.
                Some(Ok(Type::any()))
            }

            (Type::SpecialForm(special_form), _)
                if special_form.class(db, env).is_special_form() =>
            {
                Some(Ok(todo_type!("Inference of subscript on special form")))
            }

            (Type::KnownInstance(known_instance), _)
                if known_instance.class(db).is_special_form() =>
            {
                Some(Ok(todo_type!("Inference of subscript on special form")))
            }

            // Upper-bounded and unconstrained type variables use ordinary method lookup.
            (
                Type::FunctionLiteral(_)
                | Type::WrapperDescriptor(_)
                | Type::BoundMethod(_)
                | Type::DataclassDecorator(_)
                | Type::DataclassTransformer(_)
                | Type::Callable(_)
                | Type::ModuleLiteral(_)
                | Type::ClassLiteral(_)
                | Type::GenericAlias(_)
                | Type::SubclassOf(_)
                | Type::AlwaysFalsy
                | Type::AlwaysTruthy
                | Type::ProtocolInstance(_)
                | Type::PropertyInstance(_)
                | Type::SlotDescriptor(_)
                | Type::BoundSuper(_)
                | Type::TypeIs(_)
                | Type::TypeGuard(_)
                | Type::TypeForm(_)
                | Type::TypedDict(_)
                | Type::NewTypeInstance(_)
                | Type::NominalInstance(_)
                | Type::SpecialForm(_)
                | Type::KnownInstance(_)
                | Type::LiteralValue(_)
                | Type::TypeVar(_)
                | Type::KnownBoundMethod(_),
                _,
            ) => None,
        };

        if let Some(inferred) = inferred {
            return inferred;
        }

        // If the class defines `__getitem__`, return its return type.
        //
        // See: https://docs.python.org/3/reference/datamodel.html#class-getitem-versus-getitem
        if let Some(result) = DunderMethod::GetItem.call(db, env, value_ty, slice_ty, tcx) {
            return result;
        }

        // Otherwise, if the value is itself a class and defines `__class_getitem__`,
        // return its return type.
        //
        // TODO: lots of classes are only subscriptable at runtime on Python 3.9+,
        // *but* we should also allow them to be subscripted in stubs
        // (and in annotations if `from __future__ import annotations` is enabled),
        // even if the target version is Python 3.8 or lower,
        // despite the fact that there will be no corresponding `__class_getitem__`
        // method in these `sys.version_info` branches.
        if value_ty.is_subtype_of(db, env, KnownClass::Type.to_instance(db, env)) {
            if let Some(result) =
                DunderMethod::ClassGetItem.call(db, env, value_ty, slice_ty, TypeContext::default())
            {
                return result;
            }

            if let Type::ClassLiteral(class) = value_ty {
                if class.is_known(db, KnownClass::Type) {
                    return Ok(KnownClass::GenericAlias.to_instance(db, env));
                }

                if class.generic_context(db).is_some() {
                    // TODO: specialize the generic class using these explicit type
                    // variable assignments. This branch is only encountered when an
                    // explicit class specialization appears inside of some other subscript
                    // expression, e.g. `tuple[list[int], ...]`. We have already inferred
                    // the type of the outer subscript slice as a value expression, which
                    // means we can't re-infer the inner specialization here as a type
                    // expression.
                    return Ok(value_ty);
                }

                if class.iter_mro(db).any(|base| base == ClassBase::Generic) {
                    return Err(SubscriptError::new(
                        Type::unknown(),
                        SubscriptErrorKind::NonGenericClass { class },
                    ));
                }
            }

            return Err(SubscriptError::new(
                Type::unknown(),
                SubscriptErrorKind::NotSubscriptable {
                    value_ty,
                    method: DunderMethod::ClassGetItem,
                },
            ));
        } else if expr_context != ast::ExprContext::Store {
            return Err(SubscriptError::new(
                Type::unknown(),
                SubscriptErrorKind::NotSubscriptable {
                    value_ty,
                    method: DunderMethod::GetItem,
                },
            ));
        }

        Ok(Type::unknown())
    }
}
