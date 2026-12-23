//! basedpython: `type def` type functions.
//!
//! A `type def` is a function from types to a type. It is applied with `[]` in a type expression,
//! and is evaluated by running its body in python:
//!
//! ```by
//! type def F[X]:
//!     if X <= int:
//!         return int
//!     return str
//!
//! def f() -> F[bool]     # int
//! ```
//!
//! - [`process`] keeps the python processes that run bodies
//! - [`program`] makes the python a body runs as
//! - [`oracle`] answers what a body asks about its arguments, and reads what it returns
//! - [`reach`] says which types it takes an application to know
//! - [`named`] says what type a value of a body names, where only the type of the value is known
//!
//! An application to arguments that mention a type parameter is kept as a
//! [`DeferredType`] until they are known, and is taken for
//! [`unevaluated_type`] until then.

mod named;
mod oracle;
mod process;
mod program;
mod reach;

use std::cell::RefCell;

use ruff_db::files::File;
use ruff_python_ast::helpers::TypeModifier;
use rustc_hash::FxHashSet;
use ty_module_resolver::{SearchPath, file_to_module};
use ty_python_core::global_scope;

use crate::Db;
use crate::types::deferred::{DeferredOperation, DeferredType};
use crate::types::function::{FunctionType, OverloadLiteral};
use crate::types::generics::{GenericContext, Specialization};
use crate::types::inferred_signature::inferred_return_type;
use crate::types::literal::LiteralValueTypeKind;
use crate::types::signatures::{Parameter, Signature};
use crate::types::tuple::{Tuple, TupleSpec, TupleType};
use crate::types::visitor::{any_over_type, any_over_type_including_alias_arguments};
use crate::types::{
    BoundTypeVarInstance, ClassLiteral, ClassType, KnownClass, ProgramEnvironment, Type,
    TypeAliasType, UnionType,
};

pub(crate) use named::{
    NamedType, TypeOperator, apply_type_operator, is_plain_value, named_type, subscripted_type,
    type_of_type_info, with_open_elements, with_open_parameters,
};
use named::{named_types, type_info};
pub use process::{type_function_runs, type_functions_unanswered};
pub use program::{TypeFunctionLowering, set_type_function_lowering};
pub(crate) use reach::{applies_elsewhere, member_applies, relation_applies, value_applies};

/// The result of applying a `type def`.
#[derive(Clone, Debug, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) enum TypeFnOutcome<'db> {
    /// The body returned a type.
    Type(Type<'db>),
    /// The type arguments are turned away, with this message: the body returned `TypeError(...)`,
    /// or was not run because they are not what the bounds of the type parameters take.
    TypeError(String),
    /// The application could not be evaluated, for this reason. That says nothing about the
    /// arguments.
    Failed(String),
    /// The body may not be run, for this reason. That says nothing about the arguments.
    Refused(String),
}

/// The arguments of an application, one for each type parameter.
#[salsa::interned(debug, heap_size = ruff_memory_usage::heap_size)]
pub(crate) struct TypeFnArguments<'db> {
    #[returns(deref)]
    pub(crate) arguments: Box<[Type<'db>]>,
}

// The Salsa heap is tracked separately.
impl get_size2::GetSize for TypeFnArguments<'_> {}

/// Applies `function`, a `type def`, to `arguments`.
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _, _| depends_on_itself(),
    cycle_fn = |_, _, _: &TypeFnOutcome<'db>, _, _, _| depends_on_itself(),
    heap_size = ruff_memory_usage::heap_size,
)]
pub(crate) fn evaluate_type_fn<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
    arguments: TypeFnArguments<'db>,
) -> TypeFnOutcome<'db> {
    let definition = function.definition(db);
    let env = &ProgramEnvironment::from_definition(definition);
    // asked before a process is started for it
    if let Err(refusal) = execution_is_permitted(db, function.file(db)) {
        return TypeFnOutcome::Refused(refusal);
    }
    // an argument whose type is still being worked out
    if arguments
        .arguments(db)
        .iter()
        .any(|argument| is_divergent(db, env, *argument))
    {
        return depends_on_itself();
    }
    if let Some(context) = generic_context(db, function) {
        let name = function.name(db);
        let arguments = arguments.arguments(db);
        if let Err(error) = check_bounds(db, env, name, context, arguments) {
            return TypeFnOutcome::TypeError(error);
        }
    }

    let worker = db
        .type_function_interpreter()
        .inspect_err(process::count_unanswered)
        .and_then(|interpreter| process::Worker::acquire(&interpreter));
    let mut worker = match worker {
        Ok(worker) => worker,
        Err(error) => return TypeFnOutcome::Failed(error),
    };
    let scope = global_scope(db, definition.program_file(db));
    let outcome = oracle::Conversation::new(db, env, scope, &mut worker)
        .apply(function, arguments.arguments(db));
    match outcome {
        Ok(outcome) => {
            worker.release();
            outcome
        }
        Err(error) => TypeFnOutcome::Failed(error),
    }
}

/// The result where a body asks about a type that this very application is a part of.
fn depends_on_itself<'db>() -> TypeFnOutcome<'db> {
    TypeFnOutcome::Failed("it asks about a type that depends on this application".to_string())
}

/// Whether `ty` holds the placeholder for a type that is still being worked out.
fn is_divergent<'db>(db: &'db dyn Db, env: &ProgramEnvironment<'db>, ty: Type<'db>) -> bool {
    any_over_type(db, env, ty, false, |ty| matches!(ty, Type::Divergent(_)))
}

/// The environment variable that disables type functions, see [`execution_is_permitted`].
pub(crate) const NO_TYPE_FUNCTIONS: &str = "BY_NO_TYPE_FUNCTIONS";

/// Whether a type function defined in `file` may be executed.
///
/// Executing a type function runs arbitrary code with the checker's authority, so
/// merely *checking* a project must not run code that came from somewhere else.
/// Only first-party files — the ones the author is already responsible for — are
/// executed; anything from site-packages, a vendored stub, or the standard library
/// is refused and degrades to the declared return type.
///
/// `BY_NO_TYPE_FUNCTIONS=1` disables execution entirely, for checking untrusted
/// code (CI on a pull request, a web playground) where even first-party code
/// should not run. A system says the same of a project it does not trust, as the language
/// server does in an untrusted workspace.
fn execution_is_permitted(db: &dyn Db, file: File) -> Result<(), String> {
    if std::env::var_os(NO_TYPE_FUNCTIONS).is_some() {
        return Err(
            "type functions are disabled (`BY_NO_TYPE_FUNCTIONS` is set), so this \
             application uses the declared return type"
                .to_string(),
        );
    }

    if !db.system().may_run_project_code() {
        return Err(
            "type functions are not run in an untrusted workspace, so this application uses the \
             declared return type"
                .to_string(),
        );
    }

    let is_first_party = file_to_module(db, crate::types::context::chosen_resolver_file(db, file))
        .and_then(|module| module.search_path(db).map(SearchPath::is_first_party))
        .unwrap_or(false);

    if is_first_party {
        Ok(())
    } else {
        Err(
            "this type function is not first-party, and a type function is only \
             executed when it belongs to the project being checked"
                .to_string(),
        )
    }
}

fn type_parameters<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
) -> impl Iterator<Item = BoundTypeVarInstance<'db>> {
    generic_context(db, function)
        .into_iter()
        .flat_map(|context| context.variables(db))
}

fn generic_context<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
) -> Option<GenericContext<'db>> {
    function.signature(db).overloads.first()?.generic_context
}

/// The type written after `->`, with `arguments` in place of the type parameters.
fn annotated_return_type<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
    arguments: &[Type<'db>],
) -> Option<Type<'db>> {
    if !function.has_explicit_return_annotation(db) {
        return None;
    }
    let returns = function.signature(db).overloads.first()?.return_ty;
    Some(with_arguments(db, function, arguments, returns))
}

fn with_arguments<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
    arguments: &[Type<'db>],
    ty: Type<'db>,
) -> Type<'db> {
    match generic_context(db, function) {
        Some(context) if context.len(db) == arguments.len() => {
            ty.apply_specialization(db, context.specialize(db, arguments))
        }
        _ => ty,
    }
}

/// What an application is taken for while it cannot be evaluated: its arguments are not known yet,
/// or evaluating it failed.
///
/// This is the declared return type, or without one, the types the body can be seen to return. It
/// is not known of a `type def` that is declared to return an application of itself.
pub(crate) fn unevaluated_type<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
    arguments: &[Type<'db>],
) -> Type<'db> {
    if is_declared_by_itself(db, function) {
        return Type::unknown();
    }
    annotated_return_type(db, function, arguments).unwrap_or_else(|| {
        let ty = returned_type(db, function.literal(db).last_definition);
        with_arguments(db, function, arguments, ty.unwrap_or_else(Type::unknown))
    })
}

/// Whether what is written after the `->` of `function` applies `function`, itself or in what is
/// written after the `->` of another `type def`: `type def Nested[X] -> list[Nested[X]]`.
#[salsa::tracked(
    returns(copy),
    cycle_initial = |_, _, _, _| false,
    heap_size = ruff_memory_usage::heap_size,
)]
fn is_declared_by_itself<'db>(db: &'db dyn Db, function: FunctionType<'db>) -> bool {
    let env = &ProgramEnvironment::from_definition(function.definition(db));
    let mut seen = FxHashSet::default();
    let mut next = vec![function];
    while let Some(applied) = next.pop() {
        if !applied.has_explicit_return_annotation(db) {
            continue;
        }
        for signature in &applied.signature(db).overloads {
            for application in applications(db, env, [signature.return_ty]) {
                let Some(Type::FunctionLiteral(applied)) = application.operands(db).first() else {
                    continue;
                };
                if applied.definition(db) == function.definition(db) {
                    return true;
                }
                if seen.insert(applied.definition(db)) {
                    next.push(*applied);
                }
            }
        }
    }
    false
}

/// The type that the body of `function` can be seen to return, or `None` where the types of the
/// values it returns do not say.
pub(crate) fn returned_type<'db>(
    db: &'db dyn Db,
    function: OverloadLiteral<'db>,
) -> Option<Type<'db>> {
    let definition = function.definition(db);
    let env = &ProgramEnvironment::from_definition(definition);
    let scope = global_scope(db, definition.program_file(db));
    let returned = inferred_return_type(db, function);
    let types = named_types(db, env, scope, returned)
        .into_iter()
        // a rejection is not a type the application can have
        .filter(|named| *named != NamedType::Rejection)
        .map(|named| match named {
            NamedType::Exactly(ty) => Some(ty),
            // that it is some type, or one with a part that is not known, does not say which
            NamedType::Within(ty) => {
                let is_known =
                    !ty.is_object() && !any_over_type(db, env, ty, false, |ty| ty.is_dynamic());
                is_known.then_some(ty)
            }
            NamedType::Rejection | NamedType::Nothing | NamedType::Unknown => None,
        })
        .collect::<Option<Vec<_>>>()?;
    if types.is_empty() {
        return None;
    }
    union_in_body(db, env, &types)
}

/// What `function` is where the body of a `type def` names it: something to give type arguments to.
///
/// The body of `function` is not asked what it returns. That body may name this one.
pub(crate) fn type_function_in_body<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    function: FunctionType<'db>,
) -> Type<'db> {
    let returned = declared_return_type(db, env, function)
        .map(|declared| with_unknown_arguments(db, function, declared));
    KnownClass::TypeFunction.to_specialized_instance(db, env, &[returned.unwrap_or_else(Type::any)])
}

/// The type written after the `->` of `function`, or `None` where there is none or it takes an
/// application of a `type def` to know it, which only applying `function` may cause.
pub(crate) fn declared_return_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    function: FunctionType<'db>,
) -> Option<Type<'db>> {
    if !function.has_explicit_return_annotation(db) {
        return None;
    }
    let declared = function.signature(db).overloads.first()?.return_ty;
    (!mentions_application(db, env, declared)).then_some(declared)
}

/// `ty` as it is in the body of `function`, where no argument is known.
pub(crate) fn with_unknown_arguments<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
    ty: Type<'db>,
) -> Type<'db> {
    generic_context(db, function).map_or(ty, |context| {
        ty.apply_specialization(db, context.unknown_specialization(db, None))
    })
}

/// Whether `ty` is written with an application of a `type def`, itself or in the value of a type
/// alias. Substituting a type parameter of it, or asking what the alias stands for, runs the body.
fn mentions_application<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> bool {
    any_over_type_including_alias_arguments(db, env, ty, |ty| match ty {
        Type::Deferred(deferred) => matches!(deferred.operation(db), DeferredOperation::TypeFn),
        Type::TypeAlias(alias) => value_applies(db, alias),
        _ => false,
    })
}

/// The union of `types`, or `None` where making it may take an application: a union leaves out a
/// member that another one covers.
fn union_in_body<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    types: &[Type<'db>],
) -> Option<Type<'db>> {
    (types.len() < 2 || !types.iter().any(|ty| relation_applies(db, env, *ty)))
        .then(|| UnionType::from_elements(db, env, types.iter().copied()))
}

/// What a type parameter of a `type def` is in its body: a `TypeInfo`, or a tuple of them for a
/// `*Xs`.
pub(crate) fn type_parameter_in_body<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    parameter: BoundTypeVarInstance<'db>,
) -> Type<'db> {
    let typevar = parameter.typevar(db);
    if parameter.is_typevartuple(db) {
        let value = type_of_value(db, env, typevar.pack_bound(db, env));
        return Type::homogeneous_tuple(db, env, type_info(db, env, None, value));
    }
    let value = type_of_value(db, env, typevar.upper_bound(db, env));
    type_info(db, env, Some(Type::TypeVar(parameter)), value)
}

/// The type of the `literal` of an argument whose bound is `bound`.
fn type_of_value<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    bound: Option<Type<'db>>,
) -> Type<'db> {
    match bound {
        None => Type::any(),
        Some(bound) if takes_literals_only(db, bound) => without_restrictions(db, env, bound),
        Some(bound) => {
            union_in_body(db, env, &[bound, Type::none(db, env)]).unwrap_or_else(Type::any)
        }
    }
}

/// Gives `arguments` to a generic class, as a subscript in a type expression does.
fn specialize_class<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: ClassLiteral<'db>,
    arguments: &TupleSpec<'db>,
) -> Result<ClassType<'db>, String> {
    let Some(context) = class.generic_context(db) else {
        return Err(format!("`{}` takes no type arguments", class.name(db)));
    };
    let arguments = fit_arguments(db, env, class.name(db), context, arguments)?;
    Ok(class.apply_specialization(db, |context| context.specialize(db, arguments.into_vec())))
}

/// Gives `arguments` to a generic type alias, as a subscript in a type expression does. `None` for
/// an alias that is not generic.
fn specialize_alias<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    alias: TypeAliasType<'db>,
    arguments: &TupleSpec<'db>,
) -> Option<Result<TypeAliasType<'db>, String>> {
    let context = alias.generic_context(db)?;
    Some(
        fit_arguments(db, env, alias.name(db), context, arguments).map(|arguments| {
            alias.apply_specialization(db, |context| context.specialize(db, arguments.into_vec()))
        }),
    )
}

/// Whether a signature of the function that `callable` calls mentions an application of a
/// `type def`. Asked of every call, so the answer is kept for each function.
pub(crate) fn signature_applies_type_fn<'db>(db: &'db dyn Db, callable: Type<'db>) -> bool {
    match callable {
        Type::FunctionLiteral(function) => function_applies_type_fn(db, function),
        Type::BoundMethod(method) => method
            .function(db)
            .is_some_and(|function| function_applies_type_fn(db, function)),
        _ => false,
    }
}

#[salsa::tracked(
    returns(copy),
    cycle_initial = |_, _, _, _| false,
    heap_size = ruff_memory_usage::heap_size,
)]
fn function_applies_type_fn<'db>(db: &'db dyn Db, function: FunctionType<'db>) -> bool {
    let env = &ProgramEnvironment::from_definition(function.definition(db));
    function
        .signature(db)
        .overloads
        .iter()
        .any(|signature| !type_fn_applications(db, env, signature).is_empty())
}

/// The applications of a `type def` that `signature` is written with and that depend on its type
/// parameters.
fn type_fn_applications<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    signature: &Signature<'db>,
) -> Vec<DeferredType<'db>> {
    let types = signature
        .parameters()
        .iter()
        .map(Parameter::annotated_type)
        .chain([signature.return_ty]);
    applications(db, env, types)
}

/// The applications of a `type def` that `types` are written with.
fn applications<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    types: impl IntoIterator<Item = Type<'db>>,
) -> Vec<DeferredType<'db>> {
    let found = RefCell::new(Vec::new());
    for ty in types {
        any_over_type(db, env, ty, false, |ty| {
            if let Type::Deferred(deferred) = ty
                && matches!(deferred.operation(db), DeferredOperation::TypeFn)
            {
                found.borrow_mut().push(deferred);
            }
            false
        });
    }
    found.into_inner()
}

/// Why an application that a call makes has no result.
pub(crate) enum NoResult {
    /// The type function takes no such arguments as those of the call, with this message.
    Rejected(String),
    /// The application could not be evaluated, with this message, which says nothing about them.
    NotEvaluated(String),
}

/// Why an application in `signature` has no result under `specialization`, if one has none: one
/// that is turned away, before one that could not be evaluated.
///
/// Nothing is said about an argument that is not fully known: the body may turn away `Any` where
/// it takes what the `Any` stands for.
pub(crate) fn application_without_result<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    signature: &Signature<'db>,
    specialization: Specialization<'db>,
) -> Option<NoResult> {
    let mut not_evaluated_reason = None;
    for application in type_fn_applications(db, env, signature) {
        let [Type::FunctionLiteral(function), arguments @ ..] = application.operands(db) else {
            continue;
        };
        let arguments: Box<[Type<'db>]> = arguments
            .iter()
            .map(|argument| argument.apply_specialization(db, specialization))
            .collect();
        if DeferredType::is_deferred(db, env, &arguments)
            || arguments
                .iter()
                .any(|argument| any_over_type(db, env, *argument, false, |ty| ty.is_dynamic()))
        {
            continue;
        }
        match evaluate_type_fn(db, *function, TypeFnArguments::new(db, arguments)) {
            TypeFnOutcome::Type(_) | TypeFnOutcome::Refused(_) => {}
            TypeFnOutcome::TypeError(message) => return Some(NoResult::Rejected(message.clone())),
            TypeFnOutcome::Failed(message) => {
                not_evaluated_reason.get_or_insert_with(|| not_evaluated(db, *function, message));
            }
        }
    }
    not_evaluated_reason.map(NoResult::NotEvaluated)
}

/// The report of an application that could not be evaluated.
pub(crate) fn not_evaluated<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
    reason: &str,
) -> String {
    format!("`{}` could not be evaluated: {reason}", function.name(db))
}

/// Why an application cannot have the type arguments it was given, with a message.
pub(crate) enum TypeArgumentsError {
    /// They cannot be shared out among the type parameters, whatever types they are.
    DoNotFit(String),
    /// One is not what the bound of its type parameter takes.
    OutOfBounds(String),
}

/// Gives each type parameter of `function` its argument out of the ones an application was
/// `given`, or explains why they do not fit.
pub(crate) fn bind_type_arguments<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    function: FunctionType<'db>,
    given: &TupleSpec<'db>,
) -> Result<Box<[Type<'db>]>, TypeArgumentsError> {
    let name = function.name(db);
    let Some(context) = generic_context(db, function) else {
        return Err(TypeArgumentsError::DoNotFit(format!(
            "`{name}` takes no type arguments"
        )));
    };
    let arguments =
        fit_arguments(db, env, name, context, given).map_err(TypeArgumentsError::DoNotFit)?;
    check_bounds(db, env, name, context, &arguments).map_err(TypeArgumentsError::OutOfBounds)?;
    Ok(arguments)
}

/// Fits `given` to the type parameters of `context`: checks how many there are, gathers the ones a
/// `*Xs` takes into a tuple type, and fills in defaults.
fn fit_arguments<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    name: &str,
    context: GenericContext<'db>,
    given: &TupleSpec<'db>,
) -> Result<Box<[Type<'db>]>, String> {
    let parameters: Vec<_> = context.variables(db).collect();
    if let Some(parameter) = parameters
        .iter()
        .find(|parameter| parameter.is_paramspec(db) || parameter.is_keyword_variadic(db))
    {
        return Err(format!(
            "`{name}` takes a parameter list as `**{}`, which a type def cannot pass or be passed",
            parameter.name(db)
        ));
    }

    let pack = parameters
        .iter()
        .position(|parameter| parameter.is_typevartuple(db));
    let required = parameters
        .iter()
        .filter(|parameter| !parameter.is_typevartuple(db) && parameter.default_type(db).is_none())
        .count();
    let wrong_count = |actual: usize| {
        let expected = if pack.is_some() || required < parameters.len() && actual < required {
            format!("at least {required}")
        } else if required < parameters.len() {
            format!("at most {}", parameters.len())
        } else {
            required.to_string()
        };
        let counted = if pack.is_none() && actual > required {
            parameters.len()
        } else {
            required
        };
        format!(
            "`{name}` takes {expected} type argument{}, but {actual} {} given",
            if counted == 1 { "" } else { "s" },
            if actual == 1 { "was" } else { "were" },
        )
    };

    let bound: Vec<Option<Type<'db>>> = match (given, pack) {
        (Tuple::Fixed(given), None) => {
            let given = given.elements_slice();
            if given.len() < required || given.len() > parameters.len() {
                return Err(wrong_count(given.len()));
            }
            (0..parameters.len())
                .map(|index| given.get(index).copied())
                .collect()
        }
        (Tuple::Fixed(given), Some(pack)) => {
            let given = given.elements_slice();
            if given.len() < required {
                return Err(wrong_count(given.len()));
            }
            let after = parameters.len() - pack - 1;
            let required_after = parameters[pack + 1..]
                .iter()
                .filter(|parameter| parameter.default_type(db).is_none())
                .count();
            let before = pack.min(given.len() - required_after);
            let last = after.min(given.len() - before);
            let (packed, given_after) = given[before..].split_at(given.len() - before - last);
            given[..before]
                .iter()
                .copied()
                .map(Some)
                .chain(std::iter::repeat_n(None, pack - before))
                .chain([Some(Type::heterogeneous_tuple(
                    db,
                    env,
                    packed.iter().copied(),
                ))])
                .chain(given_after.iter().copied().map(Some))
                .chain(std::iter::repeat_n(None, after - last))
                .collect()
        }
        (Tuple::Variable(given), Some(pack))
            if given.prefix_elements().len() >= pack
                && given.suffix_elements().len() >= parameters.len() - pack - 1 =>
        {
            let after = parameters.len() - pack - 1;
            let (before, packed_prefix) = given.prefix_elements().split_at(pack);
            let suffix = given.suffix_elements();
            let (packed_suffix, last) = suffix.split_at(suffix.len() - after);
            let packed = Type::tuple(TupleType::mixed_with_segment(
                db,
                env,
                packed_prefix.iter().copied(),
                given.variable(),
                packed_suffix.iter().copied(),
            ));
            before
                .iter()
                .copied()
                .chain([packed])
                .chain(last.iter().copied())
                .map(Some)
                .collect()
        }
        (Tuple::Variable(_), _) => {
            return Err(format!(
                "`{name}` is given an unpacked tuple of unknown length, which may not fit its \
                 type parameters"
            ));
        }
    };
    Ok(context.specialize_partial(db, bound).types(db).into())
}

/// Checks each argument against the bound of its type parameter.
///
/// `literal int` takes `Dim + 4` once `Dim` is known to be `3`, and not where it is `int`. So a
/// bound is checked where the application is written and, as [`evaluate_type_fn`] does, again once
/// the arguments are known.
fn check_bounds<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    name: &str,
    context: GenericContext<'db>,
    arguments: &[Type<'db>],
) -> Result<(), String> {
    // a bound may mention another type parameter, `[X, Y: X]`
    let specialization = context.specialize(db, arguments);
    let bound_of = |bound: Option<Type<'db>>| {
        bound.map(|bound| bound.apply_specialization(db, specialization))
    };
    let fits = |argument: Type<'db>, bound: Type<'db>| {
        let bound = if DeferredType::is_deferred(db, env, &[argument]) {
            without_restrictions(db, env, bound)
        } else {
            bound
        };
        argument.is_assignable_to(db, env, bound)
    };

    let mut position = 0;
    for (parameter, argument) in context.variables(db).zip(arguments) {
        let (bound, arguments) = bound_and_arguments(db, env, parameter, *argument);
        let bound = bound_of(bound);
        if parameter.is_typevartuple(db)
            && let Some(bound) = bound
            && parameter.typevar(db).has_whole_pack_bound(db)
        {
            if !fits(*argument, bound) {
                return Err(format!(
                    "`*{}` of `{name}` is `{}`, which is not assignable to its bound `{}`",
                    parameter.name(db),
                    argument.display(db, env),
                    bound.display(db, env),
                ));
            }
            position += arguments.len();
            continue;
        }
        for argument in arguments {
            position += 1;
            if let Some(bound) = bound
                && !fits(argument, bound)
            {
                return Err(format!(
                    "argument {position} to `{name}` is `{}`, which is not assignable to its \
                     bound `{}`",
                    argument.display(db, env),
                    bound.display(db, env),
                ));
            }
        }
    }
    check_single_values(db, env, name, context, arguments)
}

/// The bound of `parameter`, and the arguments it is the bound of: each type in a pack.
fn bound_and_arguments<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    parameter: BoundTypeVarInstance<'db>,
    argument: Type<'db>,
) -> (Option<Type<'db>>, Vec<Type<'db>>) {
    let typevar = parameter.typevar(db);
    if !parameter.is_typevartuple(db) {
        return (typevar.upper_bound(db, env), vec![argument]);
    }
    let elements = argument
        .exact_tuple_instance_spec(db)
        .map(|elements| elements.fixed_elements().copied().collect())
        .unwrap_or_default();
    (typevar.pack_bound(db, env), elements)
}

/// Checks that an argument is one value where the bound of its type parameter is a `literal` type.
///
/// `1 | 2` is assignable to `literal int`, but the body reads the value of the argument, and there
/// is not one to read.
fn check_single_values<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    name: &str,
    context: GenericContext<'db>,
    arguments: &[Type<'db>],
) -> Result<(), String> {
    let mut position = 0;
    for (parameter, argument) in context.variables(db).zip(arguments) {
        let (bound, arguments) = bound_and_arguments(db, env, parameter, *argument);
        let bound = bound.filter(|bound| takes_literals_only(db, *bound));
        for argument in arguments {
            position += 1;
            if let Some(bound) = bound
                && !DeferredType::is_deferred(db, env, &[argument])
                && !argument.is_dynamic()
                && !is_one_value(db, argument)
            {
                return Err(format!(
                    "argument {position} to `{name}` is `{}`, which is not the one value its \
                     bound `{}` takes",
                    argument.display(db, env),
                    bound.display(db, env),
                ));
            }
        }
    }
    Ok(())
}

/// Whether `bound` is `literal int`, or a union of such types.
fn takes_literals_only<'db>(db: &'db dyn Db, bound: Type<'db>) -> bool {
    match bound.resolve_type_alias(db) {
        Type::Union(union) => union
            .elements(db)
            .iter()
            .all(|element| takes_literals_only(db, *element)),
        Type::Restricted(restricted) => restricted.modifier(db) == TypeModifier::Literal,
        // `literal str` is `LiteralString`
        bound => bound == Type::literal_string(),
    }
}

/// Whether `argument` is a literal type with a value the body can read.
fn is_one_value<'db>(db: &'db dyn Db, argument: Type<'db>) -> bool {
    let Type::LiteralValue(literal) = argument.resolve_type_alias(db) else {
        return false;
    };
    !matches!(
        literal.kind(),
        LiteralValueTypeKind::LiteralString
            | LiteralValueTypeKind::Template(_)
            | LiteralValueTypeKind::IntRange(_)
    )
}

/// `bound` as far as it can be told of an argument that is not known yet: `int` for `literal int`.
fn without_restrictions<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    bound: Type<'db>,
) -> Type<'db> {
    match bound {
        Type::Union(union) => union.map(db, env, |element| without_restrictions(db, env, *element)),
        // `literal str` is `LiteralString`
        _ if bound == Type::literal_string() => KnownClass::Str.to_instance(db, env),
        _ => bound.erase_restriction(db),
    }
}
