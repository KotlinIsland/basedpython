//! What type a value of the body of a `type def` names: the class `int` names `int`, and `1` names
//! the literal type `1`.
//!
//! `_encode` of the worker says it of a value, and this says the same of a value the checker only
//! knows the type of.

use ruff_db::parsed::parsed_module;
use ty_python_core::scope::ScopeId;
use ty_python_core::semantic_index;

use super::{
    mentions_application, relation_applies, specialize_alias, specialize_class, union_in_body,
};
use crate::Db;
use crate::place::builtins_symbol;
use crate::types::anon_named_tuple::anon_named_tuple_of_fields;
use crate::types::callable::CallableType;
use crate::types::class::{CodeGeneratorKind, NamedTupleField, NamedTupleSpec};
use crate::types::class_base::ClassBase;
use crate::types::context::is_in_type_def;
use crate::types::gradual::GradualReading;
use crate::types::infer::InferenceFlags;
use crate::types::literal::LiteralValueTypeKind;
use crate::types::signatures::{CallableSignature, Parameter, Parameters, Signature};
use crate::types::special_form::SpecialFormType;
use crate::types::tuple::{Tuple, TuplePart, TupleSpec, TupleSpecBuilder, TupleType};
use crate::types::type_arguments::leaves_type_arguments_out;
use crate::types::{
    ClassLiteral, ClassType, DynamicType, InternedType, IntersectionType, KnownClass,
    KnownInstanceType, ProgramEnvironment, Type, UnionType, UnionTypeInstance,
};

/// The type that a value names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NamedType<'db> {
    /// This type.
    Exactly(Type<'db>),
    /// A type that every value of is one of this type: an `int` that is not known to be `1` names
    /// some literal type.
    Within(Type<'db>),
    /// A `TypeError`, which rejects the arguments where the body returns it.
    Rejection,
    /// No type.
    Nothing,
    /// The type of the value does not say.
    Unknown,
}

impl<'db> NamedType<'db> {
    /// Whether a value names a type, whichever one it is.
    pub(crate) const fn is_type(self) -> bool {
        matches!(self, Self::Exactly(_) | Self::Within(_))
    }

    /// The type, where only one can be meant.
    pub(crate) const fn exactly(self) -> Option<Type<'db>> {
        match self {
            Self::Exactly(ty) => Some(ty),
            Self::Within(_) | Self::Rejection | Self::Nothing | Self::Unknown => None,
        }
    }
}

/// What each member of `value` names, for a value whose type is a union.
///
/// `scope` is the module scope of the `type def`.
pub(crate) fn named_types<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    scope: ScopeId<'db>,
    value: Type<'db>,
) -> Vec<NamedType<'db>> {
    match value.resolve_type_alias(db) {
        Type::Union(union) => union
            .elements(db)
            .iter()
            // that a collection may hold other types does not name one of them
            .filter(|element| !matches!(element, Type::Dynamic(DynamicType::OpenElement)))
            .flat_map(|element| named_types(db, env, scope, *element))
            .collect(),
        value => vec![match named_by_member(db, env, scope, value) {
            // the checker only knows which type it is by running the `type def`, and what a body
            // names does not run one
            NamedType::Exactly(ty) if mentions_application(db, env, ty) => {
                NamedType::Within(Type::object())
            }
            named => named,
        }],
    }
}

/// What `value` names as a whole: one of the types its members name, where they name several.
pub(crate) fn named_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    scope: ScopeId<'db>,
    value: Type<'db>,
) -> NamedType<'db> {
    let named = named_types(db, env, scope, value);
    if let [named] = &*named {
        return *named;
    }
    if named.iter().all(|named| *named == NamedType::Nothing) {
        return NamedType::Nothing;
    }
    named
        .iter()
        .map(|named| match named {
            NamedType::Exactly(ty) | NamedType::Within(ty) => Some(*ty),
            NamedType::Rejection | NamedType::Nothing | NamedType::Unknown => None,
        })
        .collect::<Option<Vec<_>>>()
        .map_or(NamedType::Unknown, |types| {
            NamedType::Within(union_in_body(db, env, &types).unwrap_or_else(Type::object))
        })
}

fn named_by_member<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    scope: ScopeId<'db>,
    value: Type<'db>,
) -> NamedType<'db> {
    let named = |value| named_type(db, env, scope, value);
    // what the value is read as where a type is written
    let written = || {
        value
            .in_type_expression(db, scope, None, InferenceFlags::empty())
            .map_or(NamedType::Nothing, |ty| {
                // `list` is `list[*]`, as it is where the body returns it
                let ty = if leaves_type_arguments_out(db, value) {
                    ty.top_materialization(db, env)
                } else {
                    ty
                };
                if ty.is_dynamic() {
                    NamedType::Within(ty)
                } else {
                    NamedType::Exactly(ty)
                }
            })
    };
    if value.is_none(db) {
        return NamedType::Exactly(value);
    }
    if let Some(ty) = type_of_type_info(db, env, value) {
        // a `TypeInfo` stands for a type even where the checker cannot say which
        return if ty.is_dynamic() {
            NamedType::Within(ty)
        } else {
            NamedType::Exactly(ty)
        };
    }
    if let Some(elements) = value.exact_tuple_instance_spec(db) {
        return named_by_tuple(db, env, scope, &elements);
    }
    match value {
        // a value that is never there says nothing about what it would be
        Type::Dynamic(_) | Type::Divergent(_) | Type::Never => NamedType::Unknown,
        Type::LiteralValue(literal) => match literal.kind() {
            LiteralValueTypeKind::LiteralString
            | LiteralValueTypeKind::Template(_)
            | LiteralValueTypeKind::IntRange(_) => NamedType::Within(value),
            _ => NamedType::Exactly(value),
        },
        Type::TypeForm(form) => match form.type_argument(db) {
            Type::TypeVar(typevar) => {
                NamedType::Within(typevar.typevar(db).declared_ceiling(db, env))
            }
            ty => NamedType::Exactly(ty),
        },
        Type::ClassLiteral(class) if is_only_in_body(db, class) => {
            named_by_class_of_body(db, env, scope, class)
        }
        Type::KnownInstance(KnownInstanceType::TypeVar(_)) => NamedType::Unknown,
        // building the union asks what an alias in it stands for, and relates its members
        Type::KnownInstance(KnownInstanceType::UnionType(union))
            if union
                .operand_types(db, env)
                .into_iter()
                .any(|ty| mentions_application(db, env, ty) || relation_applies(db, env, ty)) =>
        {
            NamedType::Within(Type::object())
        }
        // a member of the union is only known to be some class, as in `type(X.literal) | None`
        Type::KnownInstance(KnownInstanceType::UnionType(_)) => match written() {
            NamedType::Nothing => NamedType::Within(Type::object()),
            named => named,
        },
        Type::ClassLiteral(_)
        | Type::GenericAlias(_)
        | Type::SpecialForm(_)
        | Type::KnownInstance(_) => written(),
        Type::SubclassOf(subclass_of) => {
            let instance = subclass_of.to_instance(db, env);
            if instance.is_dynamic() {
                NamedType::Unknown
            } else {
                NamedType::Within(instance)
            }
        }
        Type::Overlapping(overlapping) => named(overlapping.value_type(db, env)),
        Type::Restricted(restricted) => named(restricted.value_type(db)),
        Type::Deferred(deferred) => match deferred.reduced(db, env) {
            Type::Deferred(_) => NamedType::Unknown,
            reduced => named(reduced),
        },
        Type::TypeVar(typevar) => named(typevar.typevar(db).declared_ceiling(db, env)),
        Type::NewTypeInstance(newtype) => named(newtype.concrete_base_type(db)),
        Type::Intersection(intersection) => {
            let named: Vec<_> = intersection.iter_positive(db).map(named).collect();
            named
                .iter()
                .find(|named| named.exactly().is_some())
                .or_else(|| {
                    named.iter().find(|named| {
                        matches!(named, NamedType::Within(ty) if !ty.is_object())
                            || **named == NamedType::Rejection
                    })
                })
                .or_else(|| named.iter().find(|named| **named != NamedType::Nothing))
                .copied()
                .unwrap_or(if named.is_empty() {
                    NamedType::Within(Type::object())
                } else {
                    NamedType::Nothing
                })
        }
        _ => named_by_instance(db, env, value),
    }
}

/// What a value names that is only known to be of a class.
fn named_by_instance<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    value: Type<'db>,
) -> NamedType<'db> {
    if relation_applies(db, env, value) {
        return NamedType::Unknown;
    }
    if builtins_symbol(db, env, "TypeError")
        .place
        .ignore_possibly_undefined()
        .and_then(|class| class.to_instance_approximation(db, env))
        .is_some_and(|rejection| value.is_subtype_of(db, env, rejection))
    {
        return NamedType::Rejection;
    }
    // a value of one of these is a literal type, and which one is not known
    if [
        KnownClass::Bool,
        KnownClass::Int,
        KnownClass::Str,
        KnownClass::Bytes,
        KnownClass::Float,
        KnownClass::Complex,
        KnownClass::Enum,
    ]
    .into_iter()
    .any(|class| value.is_subtype_of(db, env, class.to_instance(db, env)))
    {
        return NamedType::Within(value);
    }
    // what python and `typing` make types of
    let could_be_a_type = [
        KnownClass::Type,
        KnownClass::GenericAlias,
        KnownClass::UnionType,
        KnownClass::NoneType,
        KnownClass::TypeInfo,
        KnownClass::SpecialForm,
        KnownClass::TypeAliasType,
        KnownClass::NewType,
        KnownClass::Int,
        KnownClass::Str,
        KnownClass::Bytes,
        KnownClass::Float,
        KnownClass::Complex,
        KnownClass::Enum,
    ]
    .into_iter()
    .map(|class| class.to_instance(db, env))
    .chain([Type::homogeneous_tuple(db, env, Type::object())])
    .any(|class| value.is_assignable_to(db, env, class) || class.is_assignable_to(db, env, value));
    if could_be_a_type {
        NamedType::Within(Type::object())
    } else {
        NamedType::Nothing
    }
}

/// What a tuple names: the tuple type of what its elements name.
fn named_by_tuple<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    scope: ScopeId<'db>,
    elements: &TupleSpec<'db>,
) -> NamedType<'db> {
    let mut is_exact = true;
    let mut names_nothing = false;
    let types = map_elements(db, env, elements, |element| {
        match named_type(db, env, scope, element) {
            NamedType::Exactly(ty) => ty,
            NamedType::Within(ty) => {
                is_exact = false;
                ty
            }
            NamedType::Unknown => {
                is_exact = false;
                Type::unknown()
            }
            NamedType::Rejection | NamedType::Nothing => {
                names_nothing = true;
                Type::unknown()
            }
        }
    });
    // an empty tuple has none of the elements a variable part may have
    if names_nothing && elements.variable_element_type(db).is_none() {
        return NamedType::Nothing;
    }
    if names_nothing {
        return NamedType::Unknown;
    }
    let ty = Type::tuple(TupleType::new(db, env.program(db), types));
    // a tuple of unknown length names a tuple of one length
    if is_exact && elements.variable_element_type(db).is_none() {
        NamedType::Exactly(ty)
    } else {
        NamedType::Within(ty)
    }
}

fn map_elements<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    elements: &TupleSpec<'db>,
    mut map: impl FnMut(Type<'db>) -> Type<'db>,
) -> TupleSpec<'db> {
    let mut mapped = TupleSpecBuilder::with_capacity(0);
    for part in elements.parts(db) {
        match part {
            TuplePart::Element(element) => mapped.push(map(element)),
            TuplePart::Run(run) => {
                let run = Tuple::homogeneous(map(run.element_type(db)));
                mapped = mapped.concat(db, env, GradualReading::Explicit, &run);
            }
        }
    }
    mapped.build()
}

/// Whether `ty` is a value that python makes a type of, or holds one. What an empty collection holds
/// is not known to be anything else.
fn has_type_value<'db>(db: &'db dyn Db, env: &ProgramEnvironment<'db>, ty: Type<'db>) -> bool {
    match ty {
        Type::ClassLiteral(_)
        | Type::GenericAlias(_)
        | Type::SubclassOf(_)
        | Type::SpecialForm(_)
        | Type::KnownInstance(_)
        | Type::Never => true,
        Type::Union(union) => union
            .elements(db)
            .iter()
            .any(|element| has_type_value(db, env, *element)),
        Type::Restricted(restricted) => has_type_value(db, env, restricted.value_type(db)),
        Type::NominalInstance(_) => {
            type_of_type_info(db, env, ty).is_some()
                || ty
                    .class_specialization(db, env)
                    .is_some_and(|(_, specialization)| {
                        specialization
                            .types(db)
                            .iter()
                            .any(|argument| has_type_value(db, env, *argument))
                    })
        }
        _ => false,
    }
}

/// `callback`, a type that a function is expected to have, with nothing known of each parameter that
/// is one of several values, where python makes a type of one of them.
///
/// `reduce(or_, [X, None])` only combines a `TypeInfo` with `None`, and not `None` with itself, as
/// the types of the function and of the list allow. What a function does with some of the values it
/// may be given is only known where the type function is applied.
pub(crate) fn with_open_parameters<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    callback: Type<'db>,
) -> Option<Type<'db>> {
    let Type::Callable(callable) = callback else {
        return None;
    };
    let is_open = |ty: Type<'db>| ty.is_union() && has_type_value(db, env, ty);
    let signatures = callable.signatures(db);
    if !signatures.iter().any(|signature| {
        signature
            .parameters()
            .iter()
            .any(|parameter| is_open(parameter.annotated_type()))
    }) {
        return None;
    }
    let opened = signatures.iter().map(|signature| {
        let parameters = signature.parameters().iter().map(|parameter| {
            if is_open(parameter.annotated_type()) {
                parameter.clone().with_annotated_type(Type::unknown())
            } else {
                parameter.clone()
            }
        });
        Signature::new(Parameters::standard(parameters), signature.return_ty)
    });
    Some(Type::Callable(CallableType::new(
        db,
        CallableSignature::from_overloads(opened),
        callable.kind(db),
    )))
}

/// `ty` with an unknown part in what it holds, where it is a collection of values that python makes
/// types of and other ones may be put in it or looked for.
pub(crate) fn with_open_elements<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> Type<'db> {
    match ty {
        Type::Union(union) => union.map(db, env, |element| with_open_elements(db, env, *element)),
        Type::Restricted(restricted) => {
            let value = restricted.value_type(db);
            let opened = with_open_elements(db, env, value);
            if opened == value { ty } else { opened }
        }
        Type::NominalInstance(_) if type_of_type_info(db, env, ty).is_none() => {
            let Some((class, specialization)) = ty.class_specialization(db, env) else {
                return ty;
            };
            if specialization.tuple(db).is_some()
                || specialization.materialization_kind(db).is_some()
            {
                return ty;
            }
            let opened: Vec<_> = specialization
                .types(db)
                .iter()
                .map(|element| {
                    let element = with_open_elements(db, env, *element);
                    if has_type_value(db, env, element) {
                        UnionType::from_two_elements(
                            db,
                            env,
                            element,
                            Type::Dynamic(DynamicType::OpenElement),
                        )
                    } else {
                        element
                    }
                })
                .collect();
            if *opened == *specialization.types(db) {
                return ty;
            }
            Type::instance(
                db,
                env,
                class.apply_specialization(db, |context| context.specialize(db, opened)),
            )
        }
        _ => ty,
    }
}

/// The type that a `TypeInfo` stands for.
pub(crate) fn type_of_type_info<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    value: Type<'db>,
) -> Option<Type<'db>> {
    if !matches!(value, Type::NominalInstance(_)) {
        return None;
    }
    value
        .known_specialization(db, env, KnownClass::TypeInfo)?
        .types(db)
        .first()
        .copied()
}

/// Whether `class` is made in the body of a `type def`. The program has no such class.
fn is_only_in_body<'db>(db: &'db dyn Db, class: ClassLiteral<'db>) -> bool {
    let scope = match class {
        ClassLiteral::Static(class) => class.definition(db).scope(db),
        ClassLiteral::Dynamic(class) => class.scope(db),
        ClassLiteral::DynamicNamedTuple(class) if class.anchor(db).anonymous_spec().is_some() => {
            return false;
        }
        ClassLiteral::DynamicNamedTuple(class) => class.scope(db),
        ClassLiteral::DynamicTypedDict(class) => class.scope(db),
        ClassLiteral::DynamicEnum(class) => class.scope(db),
    };
    is_scope_in_type_def(db, scope)
}

/// What `class` names, which the body makes: the fields of a named tuple, or nothing.
fn named_by_class_of_body<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    scope: ScopeId<'db>,
    class: ClassLiteral<'db>,
) -> NamedType<'db> {
    let fields = class
        .iter_mro(db)
        .filter_map(ClassBase::into_class)
        .find_map(|base| match base.class_literal(db) {
            ClassLiteral::DynamicNamedTuple(class) => Some(class.spec(db)),
            ClassLiteral::Static(class)
                if CodeGeneratorKind::from_class(db, class.into())
                    == Some(CodeGeneratorKind::NamedTuple) =>
            {
                let fields = class
                    .fields(db, None, CodeGeneratorKind::NamedTuple)
                    .iter()
                    .map(|(name, field)| NamedTupleField {
                        name: name.clone(),
                        ty: field.declared_ty,
                        default: None,
                        definition: None,
                    })
                    .collect();
                Some(NamedTupleSpec::known(db, fields))
            }
            _ => None,
        });
    match fields {
        Some(fields) if fields.has_known_fields(db) => {
            let fields = fields
                .fields(db)
                .iter()
                .map(|field| NamedTupleField {
                    default: None,
                    definition: None,
                    ..field.clone()
                })
                .collect();
            let class = anon_named_tuple_of_fields(db, env, scope.program_file(db), fields);
            NamedType::Exactly(Type::instance(
                db,
                env,
                ClassType::NonGeneric(ClassLiteral::DynamicNamedTuple(class)),
            ))
        }
        Some(_) => NamedType::Unknown,
        // a metaclass of the project may make something else of the `class` statement
        None if class
            .metaclass(db)
            .as_class_literal()
            .is_some_and(|metaclass| metaclass.known(db).is_some()) =>
        {
            NamedType::Nothing
        }
        None => NamedType::Unknown,
    }
}

/// Whether what is written in `scope` is in the body of a `type def`.
#[salsa::tracked(returns(copy), heap_size = ruff_memory_usage::heap_size)]
fn is_scope_in_type_def<'db>(db: &'db dyn Db, scope: ScopeId<'db>) -> bool {
    let file = scope.program_file(db);
    is_in_type_def(
        semantic_index(db, file),
        &parsed_module(db, file.python_file(db)).load(db),
        scope.file_scope_id(db),
    )
}

/// The `TypeInfo` of `ty`, or of a type that is not known.
pub(crate) fn type_info<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Option<Type<'db>>,
    value: Type<'db>,
) -> Type<'db> {
    // where a union has several of these, they are related to each other
    let ty = ty.filter(|ty| matches!(ty, Type::TypeVar(_)) || !relation_applies(db, env, *ty));
    KnownClass::TypeInfo.to_specialized_instance(
        db,
        env,
        &[ty.unwrap_or_else(Type::unknown), value],
    )
}

/// An operator of a body that gives a type.
#[derive(Clone, Copy, Debug)]
pub(crate) enum TypeOperator {
    Union,
    Intersection,
    Complement,
}

/// The `TypeInfo` that `operator` gives for operands that each name a type, or `None` where one
/// does not.
pub(crate) fn apply_type_operator<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    operator: TypeOperator,
    operands: &[NamedType<'db>],
) -> Option<Type<'db>> {
    if !operands.iter().all(|operand| operand.is_type()) {
        return None;
    }
    let ty = operands
        .iter()
        .map(|operand| {
            operand
                .exactly()
                .filter(|ty| !relation_applies(db, env, *ty))
        })
        .collect::<Option<Vec<_>>>()
        .map(|operands| match operator {
            TypeOperator::Union => UnionType::from_elements(db, env, operands),
            TypeOperator::Intersection => IntersectionType::from_elements(db, env, operands),
            TypeOperator::Complement => UnionType::from_elements(db, env, operands).negate(db, env),
        });
    Some(type_info(db, env, ty, Type::any()))
}

/// Whether python has its own meaning for every operator on `value`: `None`, or a `bool`, `int`,
/// `str`, `bytes`, `float` or `complex`, or a tuple of only those.
pub(crate) fn is_plain_value<'db>(db: &'db dyn Db, value: Type<'db>) -> bool {
    if value.is_none(db) {
        return true;
    }
    if let Some(elements) = value.exact_tuple_instance_spec(db) {
        return elements
            .iter_element_types(db)
            .all(|element| is_plain_value(db, element));
    }
    match value {
        Type::LiteralValue(literal) => !matches!(literal.kind(), LiteralValueTypeKind::Enum(_)),
        Type::Union(union) => union
            .elements(db)
            .iter()
            .all(|element| is_plain_value(db, *element)),
        Type::NominalInstance(instance) => matches!(
            instance.known_class(db),
            Some(
                KnownClass::Bool
                    | KnownClass::Int
                    | KnownClass::Str
                    | KnownClass::Bytes
                    | KnownClass::Float
                    | KnownClass::Complex
            )
        ),
        _ => false,
    }
}

/// What a subscript in a body makes of `generic`, a class, a type alias or a form of `typing`,
/// where `arguments` are the values in the brackets. `parameters` are those of the list a
/// `Callable` is written with.
///
/// `None` for something else, whose subscript is python's own.
pub(crate) fn subscripted_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    scope: ScopeId<'db>,
    generic: Type<'db>,
    arguments: &TupleSpec<'db>,
    parameters: Option<Vec<Type<'db>>>,
) -> Option<Type<'db>> {
    let named = |argument| {
        named_type(db, env, scope, argument)
            .exactly()
            .unwrap_or_else(Type::unknown)
    };
    let types = || map_elements(db, env, arguments, named);
    let first = || {
        types()
            .iter_element_types(db)
            .next()
            .unwrap_or_else(Type::unknown)
    };
    let interned = |ty| InternedType::new(db, ty);
    let union = |ty: Type<'db>| {
        if ty.is_none(db) || ty.is_dynamic() {
            ty
        } else {
            Type::KnownInstance(KnownInstanceType::UnionType(
                UnionTypeInstance::from_type_expression(db, ty),
            ))
        }
    };
    // an argument is related to the bound of its type parameter
    let may_relate = |generic| {
        !relation_applies(db, env, generic)
            && !types()
                .iter_element_types(db)
                .any(|argument| relation_applies(db, env, argument))
    };
    let union_of_types = || {
        let types: Vec<_> = types().iter_element_types(db).collect();
        union_in_body(db, env, &types).unwrap_or_else(Type::unknown)
    };
    let class = |class: ClassLiteral<'db>| {
        if !may_relate(Type::ClassLiteral(class)) {
            return Type::from(class.unknown_specialization(db));
        }
        Type::from(
            specialize_class(db, env, class, &types())
                .unwrap_or_else(|_| class.unknown_specialization(db)),
        )
    };
    let tuple = || {
        let elements = match arguments {
            // `tuple[int, ...]`
            Tuple::Fixed(fixed)
                if let [_, rest] = fixed.elements_slice()
                    && rest
                        .as_nominal_instance()
                        .is_some_and(|rest| rest.has_known_class(db, KnownClass::EllipsisType)) =>
            {
                Tuple::homogeneous(first())
            }
            _ => types(),
        };
        Type::from(TupleType::new(db, env.program(db), elements).to_class_type(db))
    };

    Some(match generic {
        Type::ClassLiteral(generic) if generic.is_tuple(db) => tuple(),
        Type::ClassLiteral(generic) if generic.is_known(db, KnownClass::Type) => {
            Type::KnownInstance(KnownInstanceType::TypeGenericAlias(interned(first())))
        }
        Type::ClassLiteral(generic) if generic.generic_context(db).is_some() => class(generic),
        Type::KnownInstance(KnownInstanceType::TypeAliasType(alias)) => {
            alias.generic_context(db)?;
            if !may_relate(generic) {
                return Some(Type::unknown());
            }
            match specialize_alias(db, env, alias, &types())? {
                Ok(alias) => Type::KnownInstance(KnownInstanceType::TypeAliasType(alias)),
                Err(_) => Type::unknown(),
            }
        }
        Type::SpecialForm(form) => match form {
            SpecialFormType::Tuple => tuple(),
            SpecialFormType::Type => {
                Type::KnownInstance(KnownInstanceType::TypeGenericAlias(interned(first())))
            }
            SpecialFormType::Literal => {
                let ty = union_of_types();
                if ty.is_dynamic() {
                    ty
                } else {
                    Type::KnownInstance(KnownInstanceType::Literal(interned(ty)))
                }
            }
            SpecialFormType::Annotated => {
                Type::KnownInstance(KnownInstanceType::Annotated(interned(first())))
            }
            SpecialFormType::Optional => union(
                union_in_body(db, env, &[first(), Type::none(db, env)])
                    .unwrap_or_else(Type::unknown),
            ),
            SpecialFormType::Union => union(union_of_types()),
            SpecialFormType::TypingCallable | SpecialFormType::CollectionsAbcCallable => {
                let returns = types()
                    .iter_element_types(db)
                    .next_back()
                    .unwrap_or_else(Type::unknown);
                let parameters = parameters.map_or_else(Parameters::gradual_form, |parameters| {
                    Parameters::standard(parameters.into_iter().map(|parameter| {
                        Parameter::positional_only(None).with_annotated_type(named(parameter))
                    }))
                });
                Type::KnownInstance(KnownInstanceType::Callable(CallableType::single(
                    db,
                    Signature::new(parameters, returns),
                )))
            }
            SpecialFormType::LegacyStdlibAlias(alias) => alias
                .alias_spec()
                .class
                .try_to_class_literal(db, env)
                .map_or_else(Type::unknown, |generic| {
                    class(ClassLiteral::Static(generic))
                }),
            // the parameters of a class
            SpecialFormType::Generic | SpecialFormType::Protocol => return None,
            _ => Type::unknown(),
        },
        // what is made here is only given arguments again where it has a type parameter left,
        // which no value of a body has
        Type::GenericAlias(_) => Type::unknown(),
        _ => return None,
    })
}
