//! basedpython: how the type arguments of a subscript bind to the type parameters of the generic
//! it specializes
//!
//! the checker, the transpiler and the editor all read a subscript like `A[int, D=bytes]`
//! through [`bind_type_arguments`], so a name resolves to the same type parameter in each of them

use ruff_python_ast::helpers::{ParameterField, UseSiteVariance};
use ruff_python_ast::{self as ast, name::Name};

use crate::Db;
use crate::types::visitor::any_over_type;
use crate::types::{
    BoundTypeVarInstance, GenericContext, KnownInstanceType, ProgramEnvironment, SpecialFormType,
    Type,
};

/// how a type parameter takes type arguments
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TypeParameterShape {
    /// takes one type argument, by position or by name
    Single,
    /// a `*Ts`, which takes a run of positional type arguments
    Variadic,
    /// a `**Kwargs`, which takes every keyword type argument as one of its fields
    KeywordVariadic,
}

/// basedpython: what a type parameter of a bare generic is open to
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenTypeParameter {
    /// one type
    Single,
    /// any number of types
    Run,
    /// a parameter list
    Parameters,
}

/// basedpython: whether `ty`, written on its own as a type, is a generic that some of the type
/// arguments are left out of. one whose type parameters all have a default is complete without any
pub(crate) fn leaves_type_arguments_out<'db>(db: &'db dyn Db, ty: Type<'db>) -> bool {
    match ty {
        Type::ClassLiteral(class) => class
            .generic_context(db)
            .is_some_and(|context| lacks_a_default(db, context)),
        Type::KnownInstance(KnownInstanceType::TypeAliasType(alias)) => {
            alias.specialization(db).is_none()
                && alias
                    .generic_context(db)
                    .is_some_and(|context| lacks_a_default(db, context))
        }
        Type::SpecialForm(
            SpecialFormType::TypingCallable
            | SpecialFormType::CollectionsAbcCallable
            | SpecialFormType::Tuple
            | SpecialFormType::LegacyStdlibAlias(_),
        ) => true,
        _ => false,
    }
}

/// whether a type parameter of `context` has to be given a type argument
pub(crate) fn lacks_a_default<'db>(db: &'db dyn Db, context: GenericContext<'db>) -> bool {
    context
        .variables(db)
        .any(|typevar| !typevar.typevar(db).has_default(db))
}

/// basedpython: the top of `bare`, a generic class written without type arguments, over the
/// arguments that are left out, where a default that takes their place is gradual.
///
/// A default is given rather than left out, so `class A[S, T = dynamic]` written `A` is an
/// `A[out object, dynamic]`, where the top materialization of all of it would leave `T` nothing
/// unchecked. `None` where no default is gradual, as the top materialization is then the same.
pub(crate) fn top_of_left_out_arguments<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    bare: Type<'db>,
) -> Option<Type<'db>> {
    let (class, specialization) = bare.class_specialization(db, env)?;
    let context = specialization.generic_context(db);
    let is_given = |typevar: BoundTypeVarInstance<'db>| typevar.typevar(db).has_default(db);
    let given_is_gradual =
        context
            .variables(db)
            .zip(specialization.types(db))
            .any(|(typevar, given)| {
                is_given(typevar) && any_over_type(db, env, *given, false, |ty| ty.is_dynamic())
            });
    if !given_is_gradual {
        return None;
    }
    let mut types = Vec::with_capacity(context.len(db));
    let mut projections = Vec::with_capacity(context.len(db));
    for (typevar, given) in context.variables(db).zip(specialization.types(db)) {
        if is_given(typevar) {
            types.push(*given);
            projections.push(None);
        } else if typevar.is_typevartuple(db) || typevar.is_parameter_pack(db) {
            types.push(given.top_materialization(db, env));
            projections.push(None);
        } else {
            let bound = typevar.typevar(db).upper_bound(db, env);
            types.push(
                bound
                    .filter(|bound| !bound.has_typevar(db, env))
                    .unwrap_or_else(Type::object),
            );
            projections.push(Some(UseSiteVariance::Out));
        }
    }
    let specialization = context
        .specialize(db, types)
        .with_projections(db, projections.into_boxed_slice());
    Some(Type::instance(
        db,
        env,
        class.apply_specialization(db, |_| specialization),
    ))
}

impl TypeParameterShape {
    /// how `typevar` takes type arguments
    pub fn of<'db>(db: &'db dyn Db, typevar: BoundTypeVarInstance<'db>) -> Self {
        if typevar.is_typevartuple(db) {
            Self::Variadic
        } else if typevar.is_keyword_variadic(db) {
            Self::KeywordVariadic
        } else {
            Self::Single
        }
    }
}

/// the default `typevar` takes in a subscript that gives it nothing, when that default is the same
/// in every subscript. `None` without a default, and for one that names another type parameter,
/// `U = T`, which stands for what that one is given in each subscript
pub fn fixed_default<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    typevar: BoundTypeVarInstance<'db>,
) -> Option<Type<'db>> {
    typevar
        .default_type(db)
        .filter(|default| !default.has_typevar(db, env))
}

/// a type parameter as a subscript binds type arguments to it
#[derive(Clone, Copy, Debug)]
pub struct TypeArgumentParameter<'n> {
    pub name: &'n str,
    pub shape: TypeParameterShape,
    /// whether a `/` or bare `*` restricts it to position or to name
    pub given: ast::TypeParamKind,
}

impl<'n> TypeArgumentParameter<'n> {
    /// the type parameters of `context`, in declaration order
    pub(crate) fn of_context(db: &'n dyn Db, context: GenericContext<'n>) -> Vec<Self> {
        context
            .variables(db)
            .enumerate()
            .map(|(index, typevar)| TypeArgumentParameter {
                name: typevar.name(db).as_str(),
                shape: TypeParameterShape::of(db, typevar),
                given: context.type_param_kind(db, index),
            })
            .collect()
    }
}

/// what a subscript gives one type parameter
#[derive(Debug)]
pub enum TypeArgumentSlot<'a> {
    /// one type argument, written by name or by position
    Given(&'a ast::Expr),
    /// the run of positional type arguments a `*Ts` takes, in source order, which may be empty
    Run(Vec<&'a ast::Expr>),
    /// what a keyword-variadic pack holds
    Pack {
        /// the `name=type` fields, in source order
        fields: Vec<(&'a Name, &'a ast::Expr)>,
        /// the `**=type` argument, which stands for any number of fields under other names
        rest: Option<&'a ast::Expr>,
    },
    /// a keyword names a `*Ts`, which only takes a run of positional type arguments
    NamedVariadic(&'a ast::Expr),
    /// nothing, so it takes its declared default
    Default,
}

/// a type argument that [`bind_type_arguments`] binds against the rules of the parameter list,
/// or can't bind at all
#[derive(Debug)]
pub enum TypeArgumentError<'a> {
    /// a keyword names a `*Ts`
    VariadicByName {
        parameter: usize,
        argument: &'a ast::Expr,
    },
    /// a keyword names a type parameter before a `/`
    PositionalOnlyByName {
        parameter: usize,
        argument: &'a ast::Expr,
    },
    /// a positional argument reaches a type parameter after a bare `*`
    KeywordOnlyByPosition {
        parameter: usize,
        argument: &'a ast::Expr,
    },
    /// a `**=type` where there is no keyword-variadic pack for it to give fields to
    RestWithoutPack(&'a ast::Expr),
    /// a positional argument no type parameter takes
    Unmatched(&'a ast::Expr),
    /// a keyword names a type parameter an earlier keyword named, which the parser reports
    DuplicateName {
        parameter: usize,
        argument: &'a ast::Expr,
    },
    /// a keyword names no type parameter
    UnknownName {
        name: &'a Name,
        argument: &'a ast::Expr,
    },
}

/// the type arguments of a subscript, bound to the type parameters of what it specializes
#[derive(Debug)]
pub struct TypeArgumentBinding<'a> {
    /// what each type parameter is given, in declaration order
    pub slots: Vec<TypeArgumentSlot<'a>>,
    /// the type parameter each argument binds to, in source order, `None` for one that binds to
    /// none
    pub argument_parameters: Vec<Option<usize>>,
    /// what breaks the rules of the parameter list, in source order of the parameters, with the
    /// arguments no parameter takes after them
    pub errors: Vec<TypeArgumentError<'a>>,
}

/// binds `arguments` to `parameters` the way a call binds its arguments: a keyword names the
/// parameter it binds, the positional arguments fill the parameters no keyword named in order, a
/// `*Ts` takes the run of them the parameters after it leave, and a parameter given nothing takes
/// its default. a parameter after a bare `*` is meant to be given by name, and one before a `/` by
/// position: an argument given the other way is still bound, and reported. with a keyword-variadic
/// pack every keyword is one of the pack's fields, and a `**=type` any number of them
///
/// a keyword is an element of the subscript written `name=type`, which the parser spells as a
/// named expression whose target is an invalid name (see [`ast::ExprNamed::label`])
pub fn bind_type_arguments<'a>(
    parameters: &[TypeArgumentParameter<'_>],
    arguments: impl IntoIterator<Item = &'a ast::Expr>,
) -> TypeArgumentBinding<'a> {
    let arguments: Vec<TypeArgument<'a>> = arguments.into_iter().map(TypeArgument::of).collect();
    let kinds: Vec<_> = arguments.iter().map(TypeArgument::kind).collect();
    let assignment = assign(parameters, &kinds);
    let value = |index: usize| arguments[index].value();

    let slots = assignment
        .assigned
        .into_iter()
        .map(|assigned| match assigned {
            Assigned::Given(index) => TypeArgumentSlot::Given(value(index)),
            Assigned::Run(run) => TypeArgumentSlot::Run(run.into_iter().map(value).collect()),
            Assigned::Pack { fields, rest } => TypeArgumentSlot::Pack {
                fields: fields
                    .into_iter()
                    .map(|(name, index)| (name, value(index)))
                    .collect(),
                rest: rest.map(value),
            },
            Assigned::NamedVariadic(index) => TypeArgumentSlot::NamedVariadic(value(index)),
            Assigned::Default => TypeArgumentSlot::Default,
        })
        .collect();
    let errors = assignment
        .errors
        .into_iter()
        .map(|error| match error {
            AssignmentError::VariadicByName {
                parameter,
                argument,
            } => TypeArgumentError::VariadicByName {
                parameter,
                argument: value(argument),
            },
            AssignmentError::PositionalOnlyByName {
                parameter,
                argument,
            } => TypeArgumentError::PositionalOnlyByName {
                parameter,
                argument: value(argument),
            },
            AssignmentError::KeywordOnlyByPosition {
                parameter,
                argument,
            } => TypeArgumentError::KeywordOnlyByPosition {
                parameter,
                argument: value(argument),
            },
            AssignmentError::RestWithoutPack(argument) => {
                TypeArgumentError::RestWithoutPack(value(argument))
            }
            AssignmentError::Unmatched(argument) => TypeArgumentError::Unmatched(value(argument)),
            AssignmentError::DuplicateName {
                parameter,
                argument,
            } => TypeArgumentError::DuplicateName {
                parameter,
                argument: value(argument),
            },
            AssignmentError::UnknownName { name, argument } => TypeArgumentError::UnknownName {
                name,
                argument: value(argument),
            },
        })
        .collect();

    TypeArgumentBinding {
        slots,
        argument_parameters: assignment.argument_parameters,
        errors,
    }
}

/// the type parameter a positional type argument written after `arguments` would bind to, as
/// [`bind_type_arguments`] binds it
pub(crate) fn next_positional_parameter<'a>(
    parameters: &[TypeArgumentParameter<'_>],
    arguments: impl IntoIterator<Item = &'a ast::Expr>,
) -> Option<usize> {
    let mut kinds: Vec<_> = arguments
        .into_iter()
        .map(|argument| TypeArgument::of(argument).kind())
        .collect();
    kinds.push(ArgumentKind::Positional);
    assign(parameters, &kinds)
        .argument_parameters
        .last()
        .copied()
        .flatten()
}

/// the type parameters a keyword type argument can name without breaking the rules of the
/// parameter list, in declaration order: none when a keyword-variadic pack takes every keyword as
/// one of its fields, otherwise each that takes one type argument and isn't positional-only
pub fn parameters_given_by_name(
    parameters: &[TypeArgumentParameter<'_>],
) -> impl Iterator<Item = usize> {
    let has_pack = parameters
        .iter()
        .any(|parameter| parameter.shape == TypeParameterShape::KeywordVariadic);
    parameters
        .iter()
        .enumerate()
        .filter(move |(_, parameter)| {
            !has_pack
                && parameter.shape == TypeParameterShape::Single
                && parameter.given != ast::TypeParamKind::PositionalOnly
        })
        .map(|(index, _)| index)
}

/// an element of a subscript's slice, as a keyword or a positional type argument
#[derive(Clone, Copy)]
enum TypeArgument<'a> {
    Keyword {
        name: &'a Name,
        value: &'a ast::Expr,
    },
    /// `**=type`, any number of keywords
    KeywordRest(&'a ast::Expr),
    Positional(&'a ast::Expr),
}

impl<'a> TypeArgument<'a> {
    fn of(argument: &'a ast::Expr) -> Self {
        if let ast::Expr::Named(named) = argument
            && let Some(label) = named.label()
        {
            Self::Keyword {
                name: &label.id,
                value: &named.value,
            }
        } else if let ParameterField::KeywordVariadic { .. } = ParameterField::of(argument) {
            Self::KeywordRest(argument)
        } else {
            Self::Positional(argument)
        }
    }

    /// the type the argument writes: a keyword's value, or the positional argument itself
    fn value(&self) -> &'a ast::Expr {
        match *self {
            Self::Keyword { value, .. } | Self::KeywordRest(value) | Self::Positional(value) => {
                value
            }
        }
    }

    fn kind(&self) -> ArgumentKind<'a> {
        match *self {
            Self::Keyword { name, .. } => ArgumentKind::Keyword(name),
            Self::KeywordRest(_) => ArgumentKind::KeywordRest,
            Self::Positional(_) => ArgumentKind::Positional,
        }
    }
}

/// what binding reads of a type argument
#[derive(Clone, Copy)]
enum ArgumentKind<'a> {
    /// a keyword, with the name it gives
    Keyword(&'a Name),
    /// any number of keywords
    KeywordRest,
    Positional,
}

/// what one type parameter is given, by the indices of the arguments in source order
enum Assigned<'a> {
    Given(usize),
    Run(Vec<usize>),
    Pack {
        fields: Vec<(&'a Name, usize)>,
        rest: Option<usize>,
    },
    NamedVariadic(usize),
    Default,
}

/// a [`TypeArgumentError`], by the index of the argument it is about
enum AssignmentError<'a> {
    VariadicByName { parameter: usize, argument: usize },
    PositionalOnlyByName { parameter: usize, argument: usize },
    KeywordOnlyByPosition { parameter: usize, argument: usize },
    RestWithoutPack(usize),
    Unmatched(usize),
    DuplicateName { parameter: usize, argument: usize },
    UnknownName { name: &'a Name, argument: usize },
}

struct Assignment<'a> {
    assigned: Vec<Assigned<'a>>,
    argument_parameters: Vec<Option<usize>>,
    errors: Vec<AssignmentError<'a>>,
}

/// the binding [`bind_type_arguments`] describes, of arguments read only as keywords and
/// positional arguments
fn assign<'a>(
    parameters: &[TypeArgumentParameter<'_>],
    arguments: &[ArgumentKind<'a>],
) -> Assignment<'a> {
    let pack_index = parameters
        .iter()
        .position(|parameter| parameter.shape == TypeParameterShape::KeywordVariadic);

    // each keyword, and each positional argument, by its index in source order
    let mut keywords: Vec<(usize, &'a Name)> = Vec::new();
    let mut positional: Vec<usize> = Vec::new();
    let mut rest = None;
    let mut errors = Vec::new();
    let mut argument_parameters = vec![None; arguments.len()];
    for (index, argument) in arguments.iter().enumerate() {
        match *argument {
            ArgumentKind::Keyword(name) => keywords.push((index, name)),
            // the parser reports a second one
            ArgumentKind::KeywordRest if pack_index.is_some() => {
                argument_parameters[index] = pack_index;
                rest = rest.or(Some(index));
            }
            ArgumentKind::KeywordRest => errors.push(AssignmentError::RestWithoutPack(index)),
            ArgumentKind::Positional => positional.push(index),
        }
    }

    let mut pack_fields = Vec::new();
    if let Some(pack_index) = pack_index {
        for (index, name) in keywords.drain(..) {
            argument_parameters[index] = Some(pack_index);
            pack_fields.push((name, index));
        }
    }
    let named = |keywords: &[(usize, &Name)], parameter: &TypeArgumentParameter| {
        keywords
            .iter()
            .position(|(_, name)| name.as_str() == parameter.name)
    };

    let mut positional = positional.into_iter();
    let mut assigned = Vec::with_capacity(parameters.len());
    for (parameter_index, parameter) in parameters.iter().enumerate() {
        if Some(parameter_index) == pack_index {
            assigned.push(Assigned::Pack {
                fields: std::mem::take(&mut pack_fields),
                rest: rest.take(),
            });
            continue;
        }
        if let Some(at) = named(&keywords, parameter) {
            let (index, _) = keywords.remove(at);
            argument_parameters[index] = Some(parameter_index);
            while let Some(again) = named(&keywords, parameter) {
                let (again, _) = keywords.remove(again);
                argument_parameters[again] = Some(parameter_index);
                errors.push(AssignmentError::DuplicateName {
                    parameter: parameter_index,
                    argument: again,
                });
            }
            if parameter.shape == TypeParameterShape::Variadic {
                errors.push(AssignmentError::VariadicByName {
                    parameter: parameter_index,
                    argument: index,
                });
                assigned.push(Assigned::NamedVariadic(index));
                continue;
            }
            if parameter.given == ast::TypeParamKind::PositionalOnly {
                errors.push(AssignmentError::PositionalOnlyByName {
                    parameter: parameter_index,
                    argument: index,
                });
            }
            assigned.push(Assigned::Given(index));
            continue;
        }
        if parameter.shape == TypeParameterShape::Variadic {
            // the parameters after it that take a positional argument claim theirs from the back
            let claimed_after = parameters[parameter_index + 1..]
                .iter()
                .filter(|later| {
                    later.shape != TypeParameterShape::KeywordVariadic
                        && later.given != ast::TypeParamKind::KeywordOnly
                        && named(&keywords, later).is_none()
                })
                .count();
            let run = positional.len().saturating_sub(claimed_after);
            let run: Vec<_> = positional.by_ref().take(run).collect();
            for index in &run {
                argument_parameters[*index] = Some(parameter_index);
            }
            assigned.push(Assigned::Run(run));
            continue;
        }
        match positional.next() {
            Some(index) => {
                if parameter.given == ast::TypeParamKind::KeywordOnly {
                    errors.push(AssignmentError::KeywordOnlyByPosition {
                        parameter: parameter_index,
                        argument: index,
                    });
                }
                argument_parameters[index] = Some(parameter_index);
                assigned.push(Assigned::Given(index));
            }
            None => assigned.push(Assigned::Default),
        }
    }

    errors.extend(positional.map(AssignmentError::Unmatched));
    errors.extend(
        keywords
            .into_iter()
            .map(|(argument, name)| AssignmentError::UnknownName { name, argument }),
    );

    Assignment {
        assigned,
        argument_parameters,
        errors,
    }
}

/// basedpython: what the slice `()` of a subscript of a generic with `context` writes, read as
/// python reads it.
///
/// a `.by` file writes the empty tuple type as `()`, so for a first parameter that takes one type
/// `A[()]` is `A[tuple[()]]`. python reads `X[()]` as a subscript of no arguments, which is what it
/// means where the first parameter takes a run of them, `V[()]` with `class V[*Ts]`, and where the
/// generic has a keyword pack, `K[()]` with `class K[**Kwargs]`, whose subscript is lowered to a
/// list of the pack's parts. a `ParamSpec` given no arguments is an error to python, so `P[()]` is
/// the one argument a parameter list writes, the empty one, and a `*Ts` with a default is given
/// the default, so `D[()]` with `class D[*Ts = *tuple[int]]` is `D[tuple[()]]`, and its empty
/// run is written `D[*tuple[()]]`. the checker and the transpiler both
/// read the slice by this rule, so what is checked is what runs
pub(crate) fn empty_slice_reading(db: &dyn Db, context: GenericContext<'_>) -> EmptySlice {
    if context
        .variables(db)
        .any(|typevar| typevar.typevar(db).is_keyword_variadic(db))
    {
        return EmptySlice::NoArguments;
    }
    match context.variables(db).next() {
        // python gives a `*Ts` with a default that default for `D[()]`, so `()` can't write its
        // empty run, and is the one argument it writes for any other parameter
        Some(first) if first.is_typevartuple(db) && first.default_type(db).is_none() => {
            EmptySlice::NoArguments
        }
        Some(first) if first.is_paramspec(db) => EmptySlice::EmptyParameters,
        _ => EmptySlice::EmptyTuple,
    }
}

/// basedpython: whether `X[()]` gives the first parameter of a generic with `context`, a `*Ts`,
/// its empty run where it runs. python fills in a default it has instead, so `D[()]` with
/// `class D[*Ts = *tuple[int]]` is `D[int]` there ([`empty_slice_reading`])
pub(crate) fn empty_slice_spells_an_empty_run(db: &dyn Db, context: GenericContext<'_>) -> bool {
    empty_slice_reading(db, context) == EmptySlice::NoArguments
        && context
            .variables(db)
            .next()
            .is_some_and(|first| first.is_typevartuple(db))
}

/// basedpython: what the slice `()` of a generic's subscript writes ([`empty_slice_reading`])
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EmptySlice {
    /// no type arguments at all: an empty run for a first `*Ts`, an empty keyword pack
    NoArguments,
    /// the one type argument `tuple[()]`
    EmptyTuple,
    /// the one argument a parameter list writes, with no parameters in it
    EmptyParameters,
}

/// the type arguments `slice` writes for a generic with `context`, and whether they are the
/// elements of a list of type arguments rather than the whole slice read as one
pub(crate) fn type_argument_nodes<'a>(
    db: &dyn Db,
    slice: &'a ast::Expr,
    context: Option<GenericContext<'_>>,
    basedpython: bool,
) -> (&'a [ast::Expr], bool) {
    // python reads the arguments of a generic whose one type parameter is a `ParamSpec` as the
    // list it takes, `A[int, str]` as `A[[int, str]]`. a `.by` file writes `A[(int, str)]`
    let reads_bare_parameters =
        !basedpython && context.is_some_and(|context| context.exactly_one_paramspec(db));
    let has_keyword_pack = context.is_some_and(|context| {
        context
            .variables(db)
            .any(|typevar| typevar.is_keyword_variadic(db))
    });
    match slice {
        // basedpython: an anonymous named tuple `(name: T, ...)` is a
        // single type expression, not a list of generic arguments.
        ast::Expr::Tuple(tuple) if tuple.is_anon_named_tuple => {
            (std::slice::from_ref(slice), false)
        }
        // basedpython: a Parameters spec `(int, str, /, name: T)` is a
        // single subscript argument bound to a `ParamSpec`-shaped type
        // variable. inference treats it as one type expression.
        //
        // only the parenthesized spec form qualifies. a `name=T` label on its own means the
        // keyword-subscript form instead — `A[R=str, T=int]` binds typevars by name, and
        // `A[bytes, foo=int]` on a keyword-pack context binds the pack's fields
        ast::Expr::Tuple(tuple)
            if (tuple.is_parameter_shape
                || tuple.parameter_slash().is_some()
                || tuple.parameter_star().is_some())
                && !has_keyword_pack =>
        {
            (std::slice::from_ref(slice), false)
        }
        // basedpython: a parenthesized tuple slice like `Iterable[(K, V)]`
        // is the tuple-literal type sugar (equivalent to
        // `Iterable[tuple[K, V]]`), a single type argument. unparenthesized
        // tuples remain the standard multi-arg subscript form
        // (`dict[K, V]`).
        // `A[()]` is one argument unless python reads it as none (see [`empty_slice_reading`])
        ast::Expr::Tuple(tuple)
            if tuple.parenthesized
                && basedpython
                && (!tuple.elts.is_empty()
                    || context.is_none_or(|context| {
                        empty_slice_reading(db, context) != EmptySlice::NoArguments
                    })) =>
        {
            (std::slice::from_ref(slice), false)
        }
        ast::Expr::Tuple(tuple) => {
            if reads_bare_parameters && !tuple.elts.is_empty() {
                (std::slice::from_ref(slice), false)
            } else {
                (tuple.elts.as_slice(), true)
            }
        }
        _ => (std::slice::from_ref(slice), false),
    }
}
