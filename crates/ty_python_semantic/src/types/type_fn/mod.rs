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
//!
//! An application to arguments that mention a type parameter is kept as a
//! [`DeferredType`] until they are known, and is taken for
//! [`unevaluated_type`] until then.

mod oracle;
mod process;
mod program;

use std::cell::RefCell;

use ruff_db::files::File;
use ruff_python_ast::helpers::TypeModifier;
use ty_module_resolver::{SearchPath, file_to_module};
use ty_python_core::global_scope;

use crate::Db;
use crate::place::builtins_symbol;
use crate::types::deferred::{DeferredOperation, DeferredType};
use crate::types::function::FunctionType;
use crate::types::generics::{GenericContext, Specialization};
use crate::types::infer::InferenceFlags;
use crate::types::inferred_signature::inferred_return_type;
use crate::types::literal::LiteralValueTypeKind;
use crate::types::signatures::{Parameter, Signature};
use crate::types::tuple::{Tuple, TupleSpec, TupleType};
use crate::types::visitor::any_over_type;
use crate::types::{BoundTypeVarInstance, KnownClass, ProgramEnvironment, Type, UnionType};

pub use process::type_function_runs;
pub use program::{TypeFunctionLowering, set_type_function_lowering};

/// The result of applying a `type def`.
#[derive(Clone, Debug, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) enum TypeFnOutcome<'db> {
    /// The body returned a type.
    Type(Type<'db>),
    /// The body returned `TypeError(...)`, with this message.
    TypeError(String),
    /// The application could not be evaluated, for this reason.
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
        if let Err(error) = check_bounds(db, env, name, context, arguments)
            .and_then(|()| check_single_values(db, env, name, context, arguments))
        {
            return TypeFnOutcome::Failed(error);
        }
    }

    let mut worker = match process::Worker::acquire(&db.type_function_interpreter()) {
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
/// should not run.
fn execution_is_permitted(db: &dyn Db, file: File) -> Result<(), String> {
    if std::env::var_os(NO_TYPE_FUNCTIONS).is_some() {
        return Err(
            "type functions are disabled (`BY_NO_TYPE_FUNCTIONS` is set), so this \
             application uses the declared return type"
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
/// This is the declared return type, or without one, the types the body can be seen to return.
pub(crate) fn unevaluated_type<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
    arguments: &[Type<'db>],
) -> Type<'db> {
    annotated_return_type(db, function, arguments).unwrap_or_else(|| {
        let env = &ProgramEnvironment::from_definition(function.definition(db));
        let returned = inferred_return_type(db, function.literal(db).last_definition);
        let ty = type_of_returned_value(db, env, function, returned);
        with_arguments(db, function, arguments, ty.unwrap_or_else(Type::unknown))
    })
}

/// The type a body stands for when it returns a value of type `returned`, or `None` where the type
/// of the value does not say.
fn type_of_returned_value<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    function: FunctionType<'db>,
    returned: Type<'db>,
) -> Option<Type<'db>> {
    match returned {
        Type::Union(union) => {
            let rejection = builtins_symbol(db, env, "TypeError")
                .place
                .ignore_possibly_undefined()
                .and_then(|class| class.to_instance_approximation(db, env));
            let elements = union
                .elements(db)
                .iter()
                // a rejection is not a type the application can have
                .filter(|element| {
                    rejection.is_none_or(|rejection| !element.is_subtype_of(db, env, rejection))
                })
                .map(|element| type_of_returned_value(db, env, function, *element))
                .collect::<Option<Vec<_>>>()?;
            Some(UnionType::from_elements(db, env, elements))
        }
        Type::LiteralValue(_) => Some(returned),
        // a type parameter
        Type::TypeForm(form) => Some(form.type_argument(db)),
        // a body that never returns says nothing about what it would have
        Type::Never => None,
        Type::ClassLiteral(_)
        | Type::GenericAlias(_)
        | Type::SpecialForm(_)
        | Type::KnownInstance(_) => {
            let scope = global_scope(db, function.definition(db).program_file(db));
            returned
                .in_type_expression(db, scope, None, InferenceFlags::empty())
                .ok()
        }
        _ if returned.is_none(db) => Some(returned),
        _ => None,
    }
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
    let found = RefCell::new(Vec::new());
    let types = signature
        .parameters()
        .iter()
        .map(Parameter::annotated_type)
        .chain([signature.return_ty]);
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

/// Why an application in `signature` has no result under `specialization`, if one has none.
///
/// Nothing is said about an argument that is not fully known: the body may turn away `Any` where
/// it takes what the `Any` stands for.
pub(crate) fn rejected_application<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    signature: &Signature<'db>,
    specialization: Specialization<'db>,
) -> Option<String> {
    type_fn_applications(db, env, signature)
        .into_iter()
        .find_map(|application| {
            let [Type::FunctionLiteral(function), arguments @ ..] = application.operands(db) else {
                return None;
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
                return None;
            }
            match evaluate_type_fn(db, *function, TypeFnArguments::new(db, arguments)) {
                TypeFnOutcome::Type(_) | TypeFnOutcome::Refused(_) => None,
                TypeFnOutcome::TypeError(message) => Some(message.clone()),
                TypeFnOutcome::Failed(message) => Some(not_evaluated(db, *function, message)),
            }
        })
}

/// The report of an application that could not be evaluated.
pub(crate) fn not_evaluated<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
    reason: &str,
) -> String {
    format!("`{}` could not be evaluated: {reason}", function.name(db))
}

/// Gives each type parameter of `function` its argument out of the ones an application was
/// `given`, or explains why they do not fit.
pub(crate) fn bind_type_arguments<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    function: FunctionType<'db>,
    given: &TupleSpec<'db>,
) -> Result<Box<[Type<'db>]>, String> {
    let name = function.name(db);
    match generic_context(db, function) {
        Some(context) => {
            let arguments = fit_arguments(db, env, name, context, given)?;
            check_single_values(db, env, name, context, &arguments)?;
            Ok(arguments)
        }
        None => Err(format!("`{name}` takes no type arguments")),
    }
}

/// Fits `given` to the type parameters of `context`: checks how many there are, gathers the ones a
/// `*Xs` takes into a tuple type, fills in defaults, and checks bounds.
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
    let bound = context.specialize_partial(db, bound).types(db).to_vec();
    check_bounds(db, env, name, context, &bound)?;
    Ok(bound.into_boxed_slice())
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
    Ok(())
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
