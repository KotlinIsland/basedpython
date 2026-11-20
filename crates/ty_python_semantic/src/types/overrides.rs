//! Checks relating to invalid method overrides in subclasses,
//! including (but not limited to) violations of the [Liskov Substitution Principle].
//!
//! [Liskov Substitution Principle]: https://en.wikipedia.org/wiki/Liskov_substitution_principle

mod attributes;

use bitflags::bitflags;
use ruff_db::{
    diagnostic::{Annotation, Span},
    files::FileRange,
    parsed::{ParsedModuleRef, parsed_module},
};
use ruff_python_ast::helpers::{MemberVisibility, is_let_marker_id};
use ruff_python_ast::{self as ast, PythonVersion, name::Name};
use ruff_python_stdlib::identifiers::is_mangled_private;
use ruff_text_size::Ranged;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{
    Db, ProgramEnvironment, attribute_declarations,
    lint::LintId,
    place::{DefinedPlace, Place, PlaceAndQualifiers, TypeOrigin},
    types::{
        CallableType, ClassBase, ClassLiteral, ClassType, IntersectionType, KnownClass,
        MemberLookupPolicy, Parameter, Parameters, Signature, StaticClassLiteral, Type,
        TypeContext, TypeQualifiers, UnionType,
        abstract_methods::{forwarded_implementation, type_as_abstract_method},
        call::CallArguments,
        class::{CodeGeneratorKind, FieldKind, MethodDecorator},
        constraints::ConstraintSetBuilder,
        context::InferContext,
        dedicated::django,
        diagnostic::{
            INVALID_ASSIGNMENT, INVALID_ATTRIBUTE_OVERRIDE, INVALID_DATACLASS,
            INVALID_EXPLICIT_OVERRIDE, INVALID_METHOD_OVERRIDE, INVALID_MUTABLE_OVERRIDE,
            INVALID_NAMED_TUPLE, INVALID_NAMED_TUPLE_OVERRIDE, INVALID_PROPERTY_TYPE_OVERRIDE,
            MISSING_OVERRIDE_DECORATOR, OVERRIDE_OF_FINAL_METHOD, OVERRIDE_OF_FINAL_VARIABLE,
            UNESTABLISHED_ASSERTION_GUARD, report_incompatible_base_method,
            report_invalid_method_override, report_invalid_override_visibility,
            report_invalid_reified_override, report_overridden_final_method,
            report_overridden_final_variable,
        },
        enums::{EnumMetadata, enum_metadata, is_enum_class_by_inheritance},
        function::{
            AbstractMethodKind, FunctionDecorators, FunctionType, KnownFunction, OverloadLiteral,
        },
        list_members::{
            Member, MemberWithDefinition, all_end_of_scope_members, extract_underlying_functions,
        },
        operator_domain::tests_its_operand,
        signatures::ReturnCallableTypeVarScope,
        tuple::Tuple,
    },
};
use ty_python_core::{
    definition::{Definition, DefinitionKind},
    place::ScopedPlaceId,
    place_table,
    scope::ScopeId,
    symbol::ScopedSymbolId,
    use_def_map,
};

/// Prohibited `NamedTuple` attributes that cannot be overwritten.
/// See <https://github.com/python/cpython/blob/main/Lib/typing.py> for the list.
const PROHIBITED_NAMEDTUPLE_ATTRS: &[&str] = &[
    "__new__",
    "__init__",
    "__slots__",
    "__getnewargs__",
    "_fields",
    "_field_defaults",
    "_field_types",
    "_make",
    "_replace",
    "_asdict",
    "_source",
];

// TODO: Support dynamic class literals. If we allow dynamic classes to define attributes in their
// namespace dictionary, we should also check whether those attributes are valid overrides of
// attributes in their superclasses.
pub(super) fn check_class<'db>(
    context: &InferContext<'db, '_>,
    class: StaticClassLiteral<'db>,
    inconsistent_generic_bases: bool,
) {
    let db = context.db();
    check_emitted_name_collisions(context, class);

    let configuration = OverrideRulesConfig::from(context);
    if configuration.no_rules_enabled() {
        return;
    }

    let scope = class.body_scope(db);
    let own_class_members: FxHashSet<_> = all_end_of_scope_members(db, scope).collect();
    let class_specialized = class.identity_specialization(db);
    if (configuration.check_liskov_violations() || configuration.check_override_assertions())
        && !inconsistent_generic_bases
    {
        check_inherited_conflicts(
            context,
            class,
            class_specialized,
            &own_class_members,
            configuration,
        );
    }
    let enum_info = enum_metadata(db, class.into());

    let mut bases: Vec<_> = class_specialized.iter_mro(db).skip(1).collect();
    if configuration.check_liskov_violations() {
        let generic_bases: FxHashMap<_, _> = bases
            .iter()
            .filter_map(|base| base.into_class()?.into_generic_alias())
            .map(|base| (base.origin(db), base))
            .collect();
        if !generic_bases.is_empty() {
            // Overrides must respect every inherited specialization. Keep the MRO's bases first
            // so the selected inherited method is unchanged.
            let env = &context.program_environment();
            bases.extend(
                class_specialized
                    .iter_explicit_ancestors(db, env)
                    .filter_map(ClassType::into_generic_alias)
                    .filter(|ancestor| {
                        generic_bases
                            .get(&ancestor.origin(db))
                            .is_some_and(|base| base != ancestor)
                    })
                    .map(|ancestor| ClassBase::Class(ClassType::Generic(ancestor))),
            );
        }
    }

    if configuration.check_attribute_type_violations() {
        attributes::check_instance_overrides(context, class_specialized, &bases);
    }

    #[expect(
        clippy::iter_over_hash_type,
        reason = "each class member is checked independently"
    )]
    for member in own_class_members {
        check_class_declaration(
            context,
            configuration,
            enum_info,
            class_specialized,
            scope,
            &bases,
            &member,
        );
    }
}

/// Discover inherited members and select their owners for both kinds of override check.
///
/// Source declarations, receiver assignments, and slots supply the names to check. Generated
/// members can shadow those declarations, so select the owner through member lookup rather
/// than assuming it is the class where the name was found. Explicit overrides are checked
/// separately, and a dynamic base prevents selecting a member from later in the MRO.
fn check_inherited_conflicts<'db>(
    context: &InferContext<'db, '_>,
    class: StaticClassLiteral<'db>,
    class_type: ClassType<'db>,
    own_members: &FxHashSet<MemberWithDefinition<'db>>,
    configuration: OverrideRulesConfig,
) {
    let Some((mro, first_dynamic_base)) = inherited_conflict_mro(context, class, class_type) else {
        return;
    };
    let db = context.db();
    let env = &context.program_environment();
    let mut seen: FxHashSet<Name> = own_members
        .iter()
        .map(|member| member.member.name.clone())
        .collect();
    seen.extend(class.slot_names(db).unwrap_or_default().iter().cloned());
    seen.extend(
        class_type
            .own_instance_attribute_names(db)
            .iter()
            .filter(|name| has_own_instance_declaration(db, class.body_scope(db), name))
            .filter(|name| {
                matches!(class_type.own_instance_member(db, env, name).inner.place,
                    Place::Defined(place) if place.origin == TypeOrigin::Declared)
            })
            .cloned(),
    );
    let attribute_contracts = configuration.check_attribute_type_violations().then(|| {
        mro.iter()
            .copied()
            .chain(class_type.iter_explicit_ancestors(db, env).skip(1))
            .collect::<Vec<_>>()
    });

    for (index, candidate_owner) in mro.iter().copied().enumerate() {
        if first_dynamic_base.is_some_and(|position| index >= position) {
            break;
        }
        let Some((literal, _)) = candidate_owner.static_class_literal(db) else {
            continue;
        };
        // TODO: Include synthesized methods when checking inherited conflicts. For example,
        // `Ordered.__gt__` is synthesized here and is incompatible with `AcceptsObject.__gt__`:
        //
        // ```python
        // from functools import total_ordering
        //
        // @total_ordering
        // class Ordered:
        //     def __lt__(self, other: Ordered) -> bool: ...
        //
        // class AcceptsObject:
        //     def __gt__(self, other: object) -> bool: ...
        //
        // class Conflict(Ordered, AcceptsObject): ...
        // ```
        let names = all_end_of_scope_members(db, literal.body_scope(db))
            .map(|member| (member.member.name, Some(member.first_reachable_definition)))
            .chain(
                candidate_owner
                    .own_instance_attribute_names(db)
                    .iter()
                    .chain(literal.slot_names(db).unwrap_or_default().iter())
                    .cloned()
                    .map(|name| (name, None)),
            );
        for (name, definition) in names {
            if is_mangled_private(&name)
                || name == "__hash__"
                || !seen.insert(name.clone())
                || class
                    .own_synthesized_member(db, env, None, None, &name)
                    .is_some()
            {
                continue;
            }
            let owner = mro[..=index]
                .iter()
                .copied()
                .find(|owner| {
                    !owner.own_class_member(db, env, None, &name).is_undefined()
                        || !owner.own_instance_member(db, env, &name).is_undefined()
                })
                .unwrap_or(candidate_owner);

            // basedpython: like an override written in the class itself, one inherited from an
            // earlier base has to establish what a later base's method asserts
            if configuration.check_override_assertions() && owner == candidate_owner {
                check_inherited_assertion_conflict(
                    context,
                    class,
                    class_type,
                    owner,
                    &mro[index + 1..],
                    &name,
                );
            }

            // Only a source definition on the selected owner goes to the method checker.
            // A generated member on an earlier base must not expose an older method.
            if configuration.check_method_liskov_violations()
                && owner == candidate_owner
                && let Some(definition) = definition
            {
                check_inherited_method_conflict(
                    context,
                    class,
                    class_type,
                    owner,
                    &mro[index + 1..],
                    &name,
                    definition,
                );
            }
            if let Some(contracts) = &attribute_contracts {
                attributes::check_inherited_conflict(
                    context, class, class_type, owner, contracts, &name,
                );
            }
        }
    }
}

/// basedpython: report a member that is not a `def`, inherited from one base, over a method a
/// later base declares that asserts something, unless the member carries the same assertions
///
/// ```python
/// class Mixin:
///     check = lambda self: None
///
/// class Combined(Mixin, Base): ...  # `Base.check` asserts, `Mixin.check` establishes nothing
/// ```
///
/// a `def` there is compared with the later base's method as any inherited method is, and a
/// member of a base that already inherits the asserting method was checked on that base. see
/// [`check_assertions_of_callable_override`]
fn check_inherited_assertion_conflict<'db>(
    context: &InferContext<'db, '_>,
    class: StaticClassLiteral<'db>,
    class_type: ClassType<'db>,
    owner: ClassType<'db>,
    contracts: &[ClassType<'db>],
    name: &Name,
) {
    let db = context.db();
    let env = &context.program_environment();
    let receiver = Type::instance(db, env, class_type);
    // the first base with the member is what a call reaches, and each later one with it is what a
    // `super()` call in the one before it reaches: in `class X(Sub, Mixin, Base)`, `Sub.check`'s
    // `super().check()` runs `Mixin.check`. so each has to establish what every base after it
    // asserts
    // nothing below has anything to establish unless some later base's method asserts, which is
    // the rare case, so that is asked first
    let asserting = |contract: &ClassType<'db>| match contract
        .own_class_member(db, env, None, name)
        .inner
        .place
        .raw_type()
    {
        Some(Type::FunctionLiteral(function)) => asserts_anything(db, function),
        _ => false,
    };
    if !contracts.iter().any(asserting) {
        return;
    }
    let bases: Vec<ClassType<'db>> = std::iter::once(owner)
        .chain(contracts.iter().copied())
        .collect();
    for (index, base) in bases.iter().copied().enumerate() {
        let Some((member_type, value)) = member_on_instance(db, env, base, receiver, name) else {
            continue;
        };
        if !may_be_called(db, env, value) {
            continue;
        }
        for contract_owner in bases[index + 1..].iter().copied() {
            let Some(Type::FunctionLiteral(function)) = contract_owner
                .own_class_member(db, env, None, name)
                .inner
                .place
                .raw_type()
            else {
                continue;
            };
            // one the base's own class inherits was checked on that class
            if base.is_subclass_of(db, env, contract_owner) || !asserts_anything(db, function) {
                continue;
            }
            let Some(asserting) = Type::FunctionLiteral(function)
                .try_call_dunder_get(db, env, Some(receiver), receiver.to_meta_type(db, env))
                .unwrap_or_else(|error| Some(error.fallback()))
                .map(|binding| binding.return_type)
            else {
                continue;
            };
            let Some(OverrideTypes {
                subclass: inherited,
                superclass: asserting,
                ..
            }) = method_override_types(db, env, name, value, asserting)
            else {
                continue;
            };
            if inherited.is_assignable_to(db, env, asserting) {
                continue;
            }
            let Some(builder) =
                context.report_lint(&UNESTABLISHED_ASSERTION_GUARD, class.header_range(db))
            else {
                return;
            };
            let what = if matches!(member_type, Type::FunctionLiteral(_)) {
                "is not a method of a subclass of it"
            } else {
                "is not a `def`"
            };
            let mut diagnostic = builder.into_diagnostic(format_args!(
                "`{base}.{name}`, which `{class}` inherits, {what}, so nothing checks that it \
                 establishes what `{contract}.{name}`, which it hides, asserts",
                base = base.name(db),
                class = class.name(db),
                contract = contract_owner.name(db),
            ));
            inherited
                .assignability_error_context(db, env, asserting)
                .attach_to(db, env, &mut diagnostic);
            return;
        }
    }
}

/// basedpython: the member `base` itself defines for `name`, and its value on `receiver`: a class
/// member read through its descriptor, or an attribute instances are given in a method —
/// `self.check = lambda: None` in a base's `__init__`
fn member_on_instance<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    base: ClassType<'db>,
    receiver: Type<'db>,
    name: &Name,
) -> Option<(Type<'db>, Type<'db>)> {
    if let Some(member_type) = base
        .own_class_member(db, env, None, name)
        .inner
        .place
        .raw_type()
    {
        let value = member_type
            .try_call_dunder_get(db, env, Some(receiver), receiver.to_meta_type(db, env))
            .unwrap_or_else(|error| Some(error.fallback()))
            .map_or(member_type, |binding| binding.return_type);
        return Some((member_type, value));
    }
    let member_type = base
        .own_instance_member(db, env, name)
        .inner
        .place
        .raw_type()?;
    Some((member_type, member_type))
}

/// basedpython: whether any call to `function` narrows by an assertion
fn asserts_anything<'db>(db: &'db dyn Db, function: FunctionType<'db>) -> bool {
    function.signature(db).overloads.iter().any(|signature| {
        signature
            .all_narrowing_guards(db)
            .iter()
            .any(|guard| guard.kind.is_assertion())
    })
}

/// basedpython: whether a value of type `ty` may be callable at all
///
/// one that cannot be — `check = None` — never returns from a call, so it leaves nothing a call
/// asserts unestablished. one that only sometimes can be, `None` on one branch and a `lambda` on
/// the other, has to establish it where it can
fn may_be_called<'db>(db: &'db dyn Db, env: &ProgramEnvironment<'db>, ty: Type<'db>) -> bool {
    // a type is only known not to be callable when it shares no value with any callable: an
    // `object` or a `Hashable` may well be a function, a declared `None` never is. an undeclared
    // `check = None` is widened with `Unknown`, since anything may be stored there later — a
    // `lambda` included
    !ty.is_disjoint_from(db, env, Type::Callable(CallableType::unknown(db)))
}

/// Check for a receiver annotation without inferring the method that contains it.
///
/// Only call this for the class being checked: accessing another file's declarations
/// directly would add a dependency on its AST. The caller still checks the resolved
/// member's origin, since a syntactic declaration may be inactive.
fn has_own_instance_declaration<'db>(
    db: &'db dyn Db,
    class_scope: ScopeId<'db>,
    name: &str,
) -> bool {
    attribute_declarations(db, class_scope, name).any(|(mut declarations, _)| {
        declarations.any(|declaration| declaration.declaration.definition().is_some())
    })
}

/// Check a source-defined method against the later declarations in the resolved MRO.
///
/// Both signatures are bound to the subclass receiver. Conflicts already present in the
/// selected owner's own hierarchy are suppressed.
///
/// ```python
/// class ReturnsStr:
///     def method(self) -> str: ...
///
/// class ReturnsInt:
///     def method(self) -> int: ...
///
/// class Combined(ReturnsStr, ReturnsInt): ...  # Error
/// ```
fn check_inherited_method_conflict<'db>(
    context: &InferContext<'db, '_>,
    class: StaticClassLiteral<'db>,
    class_type: ClassType<'db>,
    owner: ClassType<'db>,
    contracts: &[ClassType<'db>],
    name: &Name,
    definition: Definition<'db>,
) {
    if is_constructor_like_method(name) {
        return;
    }
    let db = context.db();
    let env = &context.program_environment();
    let receiver = Type::instance(db, env, class_type);
    let Some((selected_decorator, selected_ty)) =
        source_method_contract(db, env, owner, receiver, name)
    else {
        return;
    };
    // a method made abstract with basedpython's `abstract` keyword reads through to an
    // implementation later in the MRO. calls are checked against the abstract method and run
    // the implementation, so for that one pair it is the implementation that has to fit
    let forwarded_to = type_as_abstract_method(db, selected_ty, owner)
        .is_some_and(AbstractMethodKind::forwards)
        .then(|| forwarded_implementation(db, env, owner, contracts.iter().copied(), name))
        .flatten();

    for contract_owner in contracts.iter().copied() {
        let Some((contract_decorator, contract_ty)) =
            source_method_contract(db, env, contract_owner, receiver, name)
        else {
            continue;
        };
        // the method that has to fit is the subclass side of the comparison
        let forwarded = forwarded_to == Some(contract_owner);
        let (fitting_ty, fitted_ty) = if forwarded {
            (contract_ty, selected_ty)
        } else {
            (selected_ty, contract_ty)
        };
        let Some(OverrideTypes {
            subclass: fitting_ty,
            superclass: fitted_ty,
            ..
        }) = method_override_types(db, env, name, fitting_ty, fitted_ty)
        else {
            continue;
        };
        if selected_decorator == contract_decorator
            && fitting_ty.is_assignable_to(db, env, fitted_ty)
        {
            continue;
        }

        // `EnumType` can replace mixin dunders while constructing the enum, so the
        // inherited definitions do not necessarily describe the resulting method. For
        // example, the inherited check would otherwise compare the incompatible
        // `int.__format__` and `Enum.__format__` definitions here:
        //
        // ```python
        // from enum import Enum
        //
        // # int.__format__(self, format_spec: str, /) -> str
        // # Enum.__format__(self, format_spec: str) -> str
        // class Status(int, Enum):
        //     READY = 1
        // ```
        //
        // Keep this check specific to the enum definition so conflicts between two
        // ordinary mixins are still reported.
        if enum_class_creation_manages_conflict(db, class, name, owner, contract_owner) {
            continue;
        }

        // Do not re-emit an incompatibility that already exists in the parent's own MRO.
        // This matters for intentionally suppressed typeshed overrides such as
        // `str.__contains__` versus `Sequence.__contains__`, while still allowing a
        // receiver-sensitive incompatibility that appears only when rebound to `class`.
        // Resolve the ancestor in the parent's own MRO so that its generic specialization
        // matches the one used by the normal Liskov check on the parent.
        if let Some(parent_contract_owner) = owner
            .iter_mro(db)
            .skip(1)
            .filter_map(ClassBase::into_class)
            .find(|ancestor| ancestor.class_literal(db) == contract_owner.class_literal(db))
        {
            let parent_receiver = Type::instance(db, env, owner);
            let Some((parent_decorator, parent_ty)) =
                source_method_contract(db, env, owner, parent_receiver, name)
            else {
                continue;
            };
            let Some((ancestor_decorator, ancestor_ty)) =
                source_method_contract(db, env, parent_contract_owner, parent_receiver, name)
            else {
                continue;
            };
            if parent_decorator != ancestor_decorator
                || !is_assignable_method_override(db, env, name, parent_ty, ancestor_ty)
            {
                continue;
            }
        }

        let Some((contract_literal, _)) = contract_owner.static_class_literal(db) else {
            continue;
        };
        let contract_scope = contract_literal.body_scope(db);
        let Some(contract_symbol) = place_table(db, contract_scope).symbol_id(name) else {
            continue;
        };
        let Some(contract_definition) = symbol_definition(db, contract_scope, contract_symbol)
        else {
            continue;
        };
        let selected = (owner, definition, selected_decorator);
        let contract = (contract_owner, contract_definition, contract_decorator);
        let (fitting, fitted) = if forwarded {
            (contract, selected)
        } else {
            (selected, contract)
        };
        report_incompatible_base_method(context, class, name, fitting, fitted, || {
            fitting_ty.assignability_error_context(db, env, fitted_ty)
        });
        return;
    }
}

/// Resolve the static MRO entries for a supported multiple-inheritance join.
///
/// Return `None` for fewer than two known direct bases, invalid or incompatible bases,
/// or unsupported MRO entries. The returned list excludes the class itself and `object`.
/// The optional index identifies where the first dynamic base interrupts known lookup:
/// entries at and beyond it still constrain overrides, but cannot supply the selected member.
fn inherited_conflict_mro<'db>(
    context: &InferContext<'db, '_>,
    class: StaticClassLiteral<'db>,
    class_specialized: ClassType<'db>,
) -> Option<(Vec<ClassType<'db>>, Option<usize>)> {
    let db = context.db();
    let env = &context.program_environment();
    let mut direct_bases = Vec::new();
    for base in class.explicit_bases(db) {
        match ClassBase::try_from_explicit_base(db, env, *base, Some(class.into())) {
            Some(ClassBase::Class(base)) if base.static_class_literal(db).is_some() => {
                direct_bases.push(base);
            }
            Some(
                ClassBase::Generic
                | ClassBase::Protocol
                | ClassBase::Any
                | ClassBase::Dynamic(_)
                | ClassBase::Divergent(_),
            ) => {}
            _ => return None,
        }
    }
    if direct_bases.len() < 2 || class.try_mro(db, None).is_err() {
        return None;
    }

    let constraints = ConstraintSetBuilder::new();
    if direct_bases.iter().enumerate().any(|(index, left)| {
        direct_bases[index + 1..]
            .iter()
            .any(|right| !left.could_coexist_in_mro_with(db, env, *right, &constraints))
    }) {
        return None;
    }

    let mut mro = Vec::new();
    let mut first_dynamic_base = None;
    for base in class_specialized.iter_mro(db).skip(1) {
        match base {
            ClassBase::Class(base) if base.is_object(db) => break,
            ClassBase::Class(base) if base.static_class_literal(db).is_some() => mro.push(base),
            ClassBase::Protocol | ClassBase::Generic => {}
            ClassBase::Any | ClassBase::Dynamic(_) | ClassBase::Divergent(_) => {
                first_dynamic_base.get_or_insert(mro.len());
            }
            ClassBase::TypedDict(_) | ClassBase::Class(_) => return None,
        }
    }
    Some((mro, first_dynamic_base))
}

/// Returns a source-defined method bound to the class whose MRO is being checked.
fn source_method_contract<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    owner: ClassType<'db>,
    receiver: Type<'db>,
    name: &Name,
) -> Option<(MethodDecorator, Type<'db>)> {
    let Type::FunctionLiteral(function) = owner
        .own_class_member(db, env, None, name)
        .inner
        .place
        .raw_type()?
    else {
        return None;
    };
    let ty = Type::FunctionLiteral(function)
        .try_call_dunder_get(db, env, Some(receiver), receiver.to_meta_type(db, env))
        .unwrap_or_else(|error| Some(error.fallback()))?
        .return_type;
    Some((MethodDecorator::try_from_fn_type(db, function)?, ty))
}

/// Returns `true` when this source-level conflict involves a method replaced by `EnumType` during
/// class creation.
///
/// Restricting this to a known enum implementation still allows two ordinary mixins to contribute
/// conflicting contracts for the same method name.
fn enum_class_creation_manages_conflict<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
    name: &Name,
    selected_owner: ClassType<'db>,
    contract_owner: ClassType<'db>,
) -> bool {
    let env = ProgramEnvironment::from_scope(class.body_scope(db));
    if !is_enum_class_by_inheritance(db, &env, class) {
        return false;
    }

    if matches!(
        name.as_str(),
        "__repr__" | "__str__" | "__format__" | "__reduce_ex__"
    ) {
        return selected_owner.is_known(db, KnownClass::Enum)
            || contract_owner.is_known(db, KnownClass::Enum);
    }

    env.python_version(db) >= PythonVersion::PY311
        && Type::ClassLiteral(class.into()).is_subtype_of(
            db,
            &env,
            KnownClass::Flag.to_subclass_of(db, &env),
        )
        && matches!(
            name.as_str(),
            "__or__" | "__and__" | "__xor__" | "__ror__" | "__rand__" | "__rxor__" | "__invert__"
        )
        && (selected_owner.is_known(db, KnownClass::Flag)
            || contract_owner.is_known(db, KnownClass::Flag))
}

/// Returns the first inherited `NamedTuple` field in the MRO for `field_name`.
fn conflicting_named_tuple_field_in_mro<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
    field_name: &Name,
) -> Option<(ClassType<'db>, Option<Definition<'db>>)> {
    for class_base in class.iter_mro(db, None).skip(1) {
        let Some(superclass) = class_base.into_class() else {
            continue;
        };

        let (superclass_literal, superclass_specialization) =
            superclass.class_literal_and_specialization(db);

        if CodeGeneratorKind::NamedTuple.matches(db, superclass_literal) {
            match superclass_literal {
                ClassLiteral::Static(superclass_literal) => {
                    if let Some(field) = superclass_literal
                        .own_fields(db, superclass_specialization, CodeGeneratorKind::NamedTuple)
                        .get(field_name)
                    {
                        return Some((superclass, field.first_declaration));
                    }
                }
                ClassLiteral::DynamicNamedTuple(namedtuple) => {
                    if namedtuple.field(db, field_name).is_some() {
                        return Some((superclass, namedtuple.definition(db)));
                    }
                }
                ClassLiteral::Dynamic(_)
                | ClassLiteral::DynamicTypedDict(_)
                | ClassLiteral::DynamicEnum(_) => {}
            }
        }
    }

    None
}

/// a superclass's declaration of a member that a class's own member of the same
/// name overrides
pub(crate) struct OverriddenDeclaration<'db> {
    /// the superclass that declares it
    pub(crate) superclass: ClassType<'db>,
    /// the superclass's body scope and the member's symbol in it, or `None` when
    /// the superclass does not write the member in its body: it synthesizes it, as
    /// a dataclass does its `__init__`, one of its methods declares it as an
    /// instance attribute, or it has no body, as a functional named tuple
    pub(crate) symbol: Option<(ScopeId<'db>, ScopedSymbolId)>,
    /// whether the superclass synthesizes the member, and as what kind of class
    pub(crate) method_kind: MethodKind<'db>,
    /// whether the superclass synthesizes the member rather than declaring it,
    /// in its body or in one of its methods
    pub(crate) synthesized: bool,
    /// the member's type on the superclass, as `lookup_override_member` finds it
    pub(crate) ty: Type<'db>,
}

/// one step of the walk [`overridden_declarations`] makes up a class's MRO
pub(crate) enum OverrideStep<'db> {
    /// a base whose members cannot be known, `Any`, an unknown or a divergent
    /// base, so anything may be declared there
    Dynamic,
    /// a `TypedDict` base, whose keys are not members a class body overrides
    TypedDict,
    /// a superclass that declares the member
    Overrides(OverriddenDeclaration<'db>),
}

/// every superclass declaration the member `name` of `class` overrides, in MRO
/// order, with the dynamic and `TypedDict` bases met along the way
///
/// this is what the override checks mean by one member overriding another, and
/// the one place that says it: the checks walk it, and so do the IDE's answers
/// about overrides, where the members a member overrides are and the `override`
/// inlay hint
///
/// a superclass counts when its body binds or declares `name`, when it
/// synthesizes it, or when one of its methods declares it as an instance
/// attribute. the walk ends at the first superclass that does so without the
/// member being found on it, and `Protocol` and `Generic` are passed over
pub(crate) fn overridden_declarations<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: ClassType<'db>,
    name: &Name,
) -> Vec<OverrideStep<'db>> {
    let bases: Vec<_> = class.iter_mro(db).skip(1).collect();
    overridden_declarations_in(db, env, class, &bases, name)
}

/// [`overridden_declarations`], walking `bases` in place of the MRO of `class`
///
/// the override checks pass the MRO followed by every other specialization of a
/// generic base that `class` inherits, so that an override is held to each of them
fn overridden_declarations_in<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: ClassType<'db>,
    bases: &[ClassBase<'db>],
    name: &Name,
) -> Vec<OverrideStep<'db>> {
    let mut steps = Vec::new();

    // basedpython: a `private` member is emitted under a name python mangles per
    // class, so it is a member of its own rather than an override of anything. a
    // `protected` one keeps one name across the hierarchy, so it overrides like
    // any other member
    if is_private_to(db, class, name) {
        return steps;
    }

    for &class_base in bases {
        let superclass = match class_base {
            ClassBase::Protocol | ClassBase::Generic => continue,
            ClassBase::Any | ClassBase::Dynamic(_) | ClassBase::Divergent(_) => {
                steps.push(OverrideStep::Dynamic);
                continue;
            }
            ClassBase::TypedDict(_) => {
                steps.push(OverrideStep::TypedDict);
                continue;
            }
            ClassBase::Class(class) => class,
        };

        // basedpython: a `private` member of a superclass is emitted under a
        // name mangled with that superclass's own, so nothing a subclass
        // declares can override it. it is not a contract for this member to
        // meet, and the subclass's member is not missing an `@override`
        if is_private_to(db, superclass, name) {
            continue;
        }

        // If the member is not defined on the class itself, skip it. Functional named tuples
        // have synthesized members but no class body in which to look up their definitions.
        let (superclass_symbol, method_kind, synthesized) =
            if let Some((superclass_literal, superclass_specialization)) =
                superclass.static_class_literal(db)
            {
                let superclass_scope = superclass_literal.body_scope(db);
                let superclass_symbol_table = place_table(db, superclass_scope);
                if let Some(id) = superclass_symbol_table.symbol_id(name) {
                    let superclass_symbol = superclass_symbol_table.symbol(id);
                    if !(superclass_symbol.is_bound() || superclass_symbol.is_declared()) {
                        continue;
                    }
                    (Some((superclass_scope, id)), MethodKind::default(), false)
                } else {
                    // A method can declare an instance attribute without adding its name
                    // to the class-body symbol table:
                    //
                    // ```python
                    // class Base:
                    //     def __init__(self):
                    //         self.value: int = 0
                    //
                    // class Child(Base):
                    //     value: str  # Incompatible with Base.value.
                    // ```
                    //
                    // Keep this base as an override target even without a class-body symbol.
                    let synthesized = superclass_literal
                        .own_synthesized_member(db, env, superclass_specialization, None, name)
                        .is_some();
                    if !synthesized && superclass.own_instance_member(db, env, name).is_undefined()
                    {
                        continue;
                    }
                    (
                        None,
                        CodeGeneratorKind::from_class(db, superclass_literal.into())
                            .map(MethodKind::Synthesized)
                            .unwrap_or_default(),
                        synthesized,
                    )
                }
            } else if matches!(
                superclass.class_literal(db),
                ClassLiteral::DynamicNamedTuple(_)
            ) && !superclass
                .own_class_member(db, env, None, name)
                .is_undefined()
            {
                (
                    None,
                    MethodKind::Synthesized(CodeGeneratorKind::NamedTuple),
                    true,
                )
            } else {
                continue;
            };

        let superclass_instance_member = lookup_override_member(db, env, superclass, name);
        let Place::Defined(DefinedPlace {
            ty: superclass_type,
            ..
        }) = superclass_instance_member.place
        else {
            // If not defined on any superclass, no point in continuing to walk up the MRO
            break;
        };

        steps.push(OverrideStep::Overrides(OverriddenDeclaration {
            superclass,
            symbol: superclass_symbol,
            method_kind,
            synthesized,
            ty: superclass_type,
        }));
    }
    steps
}

fn check_class_declaration<'db>(
    context: &InferContext<'db, '_>,
    configuration: OverrideRulesConfig,
    enum_info: Option<&EnumMetadata<'db>>,
    class: ClassType<'db>,
    class_scope: ScopeId<'db>,
    bases: &[ClassBase<'db>],
    member: &MemberWithDefinition<'db>,
) {
    let db = context.db();
    let env = &context.program_environment();

    let MemberWithDefinition {
        member,
        first_reachable_definition,
    } = member;

    let instance_of_class = Type::instance(db, env, class);

    let subclass_instance_member = lookup_override_member(db, env, class, &member.name);

    let Some((literal, _)) = class.static_class_literal(db) else {
        return;
    };
    let class_kind = CodeGeneratorKind::from_class(db, literal.into());

    // basedpython: a visibility keyword where the member's name is part of how
    // the class works at runtime, or where it cannot hide the name. asked before
    // the instance lookup below, which a typed dict's key does not answer
    check_member_visibility(
        context,
        class,
        class_kind,
        enum_info,
        member,
        *first_reachable_definition,
        subclass_instance_member.qualifiers,
    );

    // basedpython: a binding the class's metaclass takes out of the namespace is not an
    // attribute of the class, so it overrides nothing
    if django::metaclass_consumes_binding(db, env, literal, &member.name)
        || django::metaclass_may_consume_binding(db, env, literal, &member.name)
    {
        return;
    }

    let Place::Defined(DefinedPlace {
        ty: type_on_subclass_instance,
        ..
    }) = subclass_instance_member.place
    else {
        return;
    };

    // Hashability may change in either direction across subclasses. Only the hash protocol's
    // signature constrains each definition; finality and override decorators are checked below.
    if member.name == "__hash__"
        && configuration.check_method_liskov_violations()
        && let Some(object_hash) = Type::object()
            .member(db, env, "__hash__")
            .place
            .ignore_possibly_undefined()
        && let Some(object_hash) = object_hash.try_upcast_to_callable(db, env)
    {
        let expected = UnionType::from_elements(
            db,
            env,
            [
                object_hash
                    .map(|callable| callable.into_regular(db))
                    .to_type(db, env),
                Type::none(db, env),
            ],
        );
        if !type_on_subclass_instance.is_assignable_to(db, env, expected)
            && let Some(builder) = context.report_lint(
                &INVALID_METHOD_OVERRIDE,
                first_reachable_definition.focus_range(db, context.module()),
            )
        {
            let mut diagnostic = builder.into_diagnostic("Invalid `__hash__` definition");
            diagnostic.set_primary_annotation_message(format_args!(
                "Expected `{}`",
                expected.display(db, env),
            ));
            type_on_subclass_instance
                .assignability_error_context(db, env, expected)
                .attach_to(db, env, &mut diagnostic);
        }
    }

    // Check for prohibited `NamedTuple` attribute overrides.
    //
    // `NamedTuple` classes have certain synthesized attributes (like `_asdict`, `_make`, etc.)
    // that cannot be overwritten. Attempting to assign to these attributes (without type
    // annotations) or define methods with these names will raise an `AttributeError` at runtime.
    match class_kind {
        Some(CodeGeneratorKind::NamedTuple) => {
            if configuration.check_invalid_named_tuple_definitions()
                && PROHIBITED_NAMEDTUPLE_ATTRS.contains(&member.name.as_str())
                && let Some(symbol_id) = place_table(db, class_scope).symbol_id(&member.name)
                && let Some(bad_definition) = use_def_map(db, class_scope)
                    .reachable_bindings(ScopedPlaceId::Symbol(symbol_id))
                    .filter_map(|binding| binding.binding.definition())
                    .find(|def| !matches!(def.kind(db), DefinitionKind::AnnotatedAssignment(_)))
                && let Some(builder) = context.report_lint(
                    &INVALID_NAMED_TUPLE,
                    bad_definition.focus_range(db, context.module()),
                )
            {
                let mut diagnostic = builder.into_diagnostic(format_args!(
                    "Cannot overwrite NamedTuple attribute `{}`",
                    member.name
                ));
                diagnostic.info("This will cause the class creation to fail at runtime");
            }
        }
        Some(policy @ CodeGeneratorKind::DataclassLike(_)) => {
            check_post_init_signature(
                context,
                configuration,
                class,
                member,
                *first_reachable_definition,
                policy,
            );
        }
        Some(
            CodeGeneratorKind::Pydantic(_)
            | CodeGeneratorKind::Django
            | CodeGeneratorKind::SqlalchemyDeclarative
            | CodeGeneratorKind::TypedDict,
        )
        | None => {}
    }

    if configuration.check_invalid_named_tuple_field_overrides()
        && let Some((superclass, overridden_field_declaration)) =
            conflicting_named_tuple_field_in_mro(db, literal, &member.name)
        && let Some(builder) = context.report_lint(
            &INVALID_NAMED_TUPLE_OVERRIDE,
            first_reachable_definition.focus_range(db, context.module()),
        )
    {
        let mut diagnostic = builder.into_diagnostic(format_args!(
            "Cannot override NamedTuple field `{}` inherited from `{}`",
            member.name,
            superclass.name(db)
        ));
        diagnostic
            .info("Subclass members are not allowed to reuse inherited NamedTuple field names");
        if let Some(first_declaration) = overridden_field_declaration
            && first_declaration.file(db) == context.file()
        {
            diagnostic.annotate(
                Annotation::secondary(
                    context.span(first_declaration.kind(db).full_range(context.module())),
                )
                .message(format_args!(
                    "Inherited NamedTuple field `{}` declared here",
                    member.name
                )),
            );
        }
    }

    // Check for invalid Enum member values.
    if let Some(enum_info) = enum_info {
        if member.name != "_value_"
            && matches!(
                first_reachable_definition.kind(db),
                DefinitionKind::Assignment(_) | DefinitionKind::AnnotatedAssignment(_)
            )
        {
            // Use the value type from `EnumMetadata` rather than `member.ty`, because
            // for annotated assignments like `X: Final = "value"`, the member may come
            // from the declaration chain (where `ty` is the declared type, e.g. `Unknown`)
            // rather than the binding chain (where `ty` is the actual value type).
            let Some(&member_value_type) = enum_info.members.get(&member.name) else {
                return;
            };

            // TODO ideally this would be a syntactic check that only matches on literal `...`
            // in the source, rather than matching on the type. But this would require storing
            // additional information in `EnumMetadata`.
            let is_ellipsis = matches!(
                member_value_type,
                Type::NominalInstance(nominal_instance)
                    if nominal_instance.has_known_class(db, KnownClass::EllipsisType)
            );
            // `auto()` values are computed at runtime by the enum metaclass,
            // so we can't validate them against _value_ or __init__ at the type level.
            let is_auto = enum_info.auto_members.contains(&member.name);
            let skip_type_check = (context.in_stub() && is_ellipsis)
                || is_auto
                || enum_info.value_construction.metaclass_may_transform_values;

            if !skip_type_check {
                if let Some(new_function) = enum_info.value_construction.new.function() {
                    check_enum_member_against_constructor_method(
                        context,
                        new_function,
                        Type::from(class),
                        member_value_type,
                        &member.name,
                        *first_reachable_definition,
                        EnumConstructorMethod::New,
                    );
                }

                if let Some(init_function) = enum_info.value_construction.init.function() {
                    check_enum_member_against_constructor_method(
                        context,
                        init_function,
                        instance_of_class,
                        member_value_type,
                        &member.name,
                        *first_reachable_definition,
                        EnumConstructorMethod::Init,
                    );
                } else if enum_info
                    .value_construction
                    .can_validate_with_value_annotation()
                    && let Some(expected_type) = enum_info.value_annotation_type()
                {
                    if !member_value_type.is_assignable_to(db, env, expected_type) {
                        if let Some(builder) = context.report_lint(
                            &INVALID_ASSIGNMENT,
                            first_reachable_definition.focus_range(db, context.module()),
                        ) {
                            let mut diagnostic = builder.into_diagnostic(format_args!(
                                "Enum member `{}` value is not assignable to expected type",
                                member.name
                            ));
                            diagnostic.info(format_args!(
                                "Expected `{}`, got `{}`",
                                expected_type.display(db, env),
                                member_value_type.display(db, env)
                            ));
                        }
                    }
                }
            }
        }
    }

    let mut subclass_overrides_superclass_declaration = false;
    let mut has_dynamic_superclass = false;
    let mut has_typeddict_in_mro = false;
    let mut liskov_check_complete = false;
    let mut missing_override_target: Option<MissingOverrideTarget<'db>> = None;
    let mut overridden_final_method = None;
    let mut overridden_final_variable: Option<(ClassType<'db>, Option<Definition<'db>>)> = None;
    // basedpython: a member emitted under a different name from the member it
    // inherits under the same written name does not override it — it sits
    // beside it, and the inherited one still answers. that is a keyword declaring
    // it narrower than what it inherits, and a plain declaration over an
    // inherited `protected` one. reported before the walk, because a private
    // member's walk does not happen
    let changed_visibility = inherited_member_visibility(db, env, class, &member.name).and_then(
        |(superclass, inherited)| {
            let declared = own_member_visibility(db, class, &member.name);
            (inherited != MemberVisibility::Private
                && emitted_name(&member.name, declared) != emitted_name(&member.name, inherited))
            .then_some((superclass, declared, inherited))
        },
    );
    if let Some((superclass, declared, inherited)) = changed_visibility {
        report_invalid_override_visibility(
            context,
            &member.name,
            *first_reachable_definition,
            class,
            superclass,
            declared,
            inherited,
        );
    }

    let mut subclass_variable_kind: Option<Option<VariableKind>> = None;

    // Track the first superclass that defines this member so we can distinguish inherited
    // conflicts from violations introduced by the child.
    let mut inherited_member_owner = None;
    let mut immediate_parent_variable_kind: Option<(ClassType<'db>, VariableKind)> = None;

    for step in overridden_declarations_in(db, env, class, bases, &member.name) {
        let OverriddenDeclaration {
            superclass,
            symbol: superclass_symbol,
            method_kind,
            ty: superclass_type,
            ..
        } = match step {
            OverrideStep::Dynamic => {
                has_dynamic_superclass = true;
                continue;
            }
            OverrideStep::TypedDict => {
                has_typeddict_in_mro = true;
                continue;
            }
            OverrideStep::Overrides(declaration) => declaration,
        };

        subclass_overrides_superclass_declaration = true;

        // Record the first overridden superclass member that is subject to the missing override
        // decorator check so that we can later confirm that the overriding definition is indeed
        // marked with the decorator.
        if configuration.check_missing_overrides()
            && missing_override_target.is_none()
            && !is_constructor_like_method(&member.name)
        {
            missing_override_target = Some(MissingOverrideTarget::for_superclass(
                db,
                superclass,
                superclass_symbol,
            ));
        }

        // An inferred receiver assignment is still an override target, but it does not
        // take ownership of a conflict inherited from an earlier declaration.
        if !superclass
            .own_class_member(db, env, None, &member.name)
            .is_undefined()
            || matches!(
                superclass
                    .own_instance_member(db, env, &member.name)
                    .inner
                    .place,
                Place::Defined(DefinedPlace {
                    origin: TypeOrigin::Declared,
                    ..
                })
            )
        {
            inherited_member_owner.get_or_insert(superclass);
        }

        if (configuration.check_final_method_overridden() && overridden_final_method.is_none())
            || (configuration.check_final_variable_overridden()
                && overridden_final_variable.is_none())
        {
            let own_class_member = superclass.own_class_member(db, env, None, &member.name);

            if configuration.check_final_method_overridden() {
                overridden_final_method = overridden_final_method.or_else(|| {
                    let (superclass_scope, superclass_symbol_id) = superclass_symbol?;

                    // TODO: `@final` should be more like a type qualifier:
                    // we should also recognise `@final`-decorated methods that don't end up
                    // as being function- or property-types (because they're wrapped by other
                    // decorators that transform the type into something else).
                    let underlying_functions = extract_underlying_functions(
                        db,
                        own_class_member.ignore_possibly_undefined()?,
                    );

                    if underlying_functions
                        .iter()
                        .any(|function| function.has_known_decorator(db, FunctionDecorators::FINAL))
                        && is_function_definition(db, superclass_scope, superclass_symbol_id)
                    {
                        Some((superclass, underlying_functions))
                    } else {
                        None
                    }
                });
            }

            if configuration.check_final_variable_overridden() {
                overridden_final_variable = overridden_final_variable.or_else(|| {
                    if !own_class_member
                        .qualifiers()
                        .contains(TypeQualifiers::FINAL)
                    {
                        return None;
                    }

                    // `let` is read-only, not `final`. but models a
                    // read-only property, so overriding it is allowed.
                    if superclass_symbol
                        .is_some_and(|(scope, id)| *is_let_declaration(db, scope, id))
                    {
                        return None;
                    }

                    // Find the declaration definition in the superclass for the secondary
                    // annotation.
                    let superclass_definition = superclass_symbol.and_then(|(scope, id)| {
                        use_def_map(db, scope)
                            .end_of_scope_symbol_declarations(id)
                            .find_map(|decl| decl.declaration.definition())
                    });

                    Some((superclass, superclass_definition))
                });
            }
        }

        // **********************************************************
        // Everything below this point in the loop
        // is about Liskov Substitution Principle checks
        // **********************************************************

        // Stop after the first violation of an enabled rule, even if its diagnostic
        // is suppressed or the override is incompatible with multiple superclasses.
        if liskov_check_complete {
            continue;
        }

        // basedpython: whether the override establishes what the base asserts is a question of
        // soundness rather than of substitutability, so it is asked whichever override rules are
        // on, and before them: they would otherwise report the same override for the same reason
        if configuration.check_override_assertions()
            && check_assertions_of_callable_override(
                context,
                class,
                &member.name,
                member.ty,
                *first_reachable_definition,
                superclass,
                superclass_type,
                type_on_subclass_instance,
            )
        {
            liskov_check_complete = true;
            continue;
        }

        if !configuration.check_liskov_violations() || member.name == "__hash__" {
            continue;
        }

        if configuration.check_attribute_liskov_violations() {
            if let Some(superclass_variable_kind) =
                effective_superclass_variable_kind(db, superclass, member.name.clone())
            {
                if immediate_parent_variable_kind.is_none() {
                    immediate_parent_variable_kind = Some((superclass, superclass_variable_kind));
                }

                let subclass_kind = *subclass_variable_kind.get_or_insert_with(|| {
                    variable_kind(
                        db,
                        env,
                        class.own_class_member(db, env, None, &member.name).inner,
                        subclass_instance_member,
                    )
                });

                if let Some(subclass_kind) = subclass_kind
                    && subclass_kind != superclass_variable_kind
                {
                    // An unannotated class-body assignment can inherit an overridden `ClassVar`
                    // declaration instead of introducing a conflicting instance variable. This
                    // also applies to augmented assignments after the initial class-body
                    // assignment, e.g. `epilog = "..."; epilog += "..."`.
                    if subclass_kind == VariableKind::Instance
                        && superclass_variable_kind == VariableKind::Class
                        && matches!(
                            first_reachable_definition.kind(db),
                            DefinitionKind::Assignment(_) | DefinitionKind::AugmentedAssignment(_)
                        )
                    {
                        continue;
                    }

                    if let Some((immediate_parent, immediate_parent_kind)) =
                        immediate_parent_variable_kind
                        && immediate_parent != superclass
                        && immediate_parent.is_subclass_of(db, env, superclass)
                        && immediate_parent_kind != superclass_variable_kind
                    {
                        continue;
                    }

                    let superclass_definition =
                        superclass_symbol.and_then(|(scope, id)| symbol_definition(db, scope, id));
                    report_invalid_attribute_override(
                        context,
                        &member.name,
                        *first_reachable_definition,
                        superclass,
                        superclass_definition,
                        subclass_kind,
                        superclass_variable_kind,
                    );
                    liskov_check_complete = true;
                    continue;
                }
            }
        }

        // Constructors may change their signature. Leave their special receiver
        // binding and `@override` checks to the method checker below.
        if !is_constructor_like_method(&member.name) {
            match attributes::check_override(
                db,
                env,
                class,
                superclass,
                inherited_member_owner,
                &member.name,
                *first_reachable_definition,
            ) {
                attributes::OverrideCheck::Callable => {}
                attributes::OverrideCheck::Attribute(Some(violation)) => {
                    violation.report(
                        context,
                        superclass,
                        &member.name,
                        *first_reachable_definition,
                        superclass_symbol.and_then(|(scope, id)| symbol_definition(db, scope, id)),
                    );
                    liskov_check_complete = context.is_lint_enabled(violation.rule());
                    continue;
                }
                attributes::OverrideCheck::Attribute(None)
                | attributes::OverrideCheck::Unavailable => continue,
            }
        }

        if !configuration.check_method_liskov_violations() {
            continue;
        }

        let Type::FunctionLiteral(subclass_function) = member.ty else {
            continue;
        };

        // Constructor signatures may differ unless `@override` requests compatibility.
        if is_constructor_like_method(&member.name)
            && !subclass_function.has_known_decorator(db, FunctionDecorators::OVERRIDE)
        {
            continue;
        }

        // Synthesized `__replace__` methods on dataclasses are not checked
        if &member.name == "__replace__"
            && class_kind.is_some_and(CodeGeneratorKind::is_dataclass_like)
        {
            continue;
        }

        // basedpython: a reified type-parameter list is part of the
        // method's runtime interface — `a.f[int]()` through the base
        // dispatches to the override's wrapper. the value-level callable
        // check below cannot see it (type parameters are phantom there),
        // so check list compatibility first
        let superclass_function = match superclass_type {
            Type::FunctionLiteral(function) => Some(function),
            Type::BoundMethod(bound_method) => bound_method.function(db),
            _ => None,
        };
        if let Some(superclass_function) = superclass_function
            && let Some(error) = crate::types::reified_infer::reified_override_error(
                db,
                env,
                superclass_function,
                subclass_function,
            )
        {
            report_invalid_reified_override(
                context,
                &member.name,
                *first_reachable_definition,
                subclass_function,
                superclass,
                error,
            );
            liskov_check_complete = true;
            continue;
        }

        // basedpython: an override may not raise more than what it
        // overrides. orthogonal to Liskov compatibility below, so it runs
        // whether or not the signatures line up
        // only against the nearest superclass defining the method: a more
        // distant ancestor's bound is already enforced on that superclass,
        // and reporting it again here blames the wrong class
        if let Some(superclass_function) = superclass_function
            && inherited_member_owner == Some(superclass)
        {
            crate::types::exceptions::check_override_raises(
                context,
                &member.name,
                subclass_function,
                superclass_function,
                superclass,
            );
        }

        let Some(OverrideTypes {
            subclass: subclass_override_type,
            superclass: superclass_override_type,
            compared_by_equality,
        }) = method_override_types(
            db,
            env,
            &member.name,
            bind_new_for_override(db, env, class, &member.name, type_on_subclass_instance),
            bind_new_for_override(db, env, class, &member.name, superclass_type),
        )
        else {
            continue;
        };

        if subclass_override_type.is_assignable_to(db, env, superclass_override_type) {
            continue;
        }

        // Do not repeat a violation that already exists in the parent's hierarchy.
        // See: https://github.com/astral-sh/ty/issues/2000
        if let Some(method_owner) = inherited_member_owner
            && method_owner != superclass
            && is_inherited_method_violation(
                db,
                env,
                bases,
                method_owner,
                superclass,
                superclass_type,
                &member.name,
            )
        {
            continue;
        }

        report_invalid_method_override(
            context,
            &member.name,
            class,
            *first_reachable_definition,
            subclass_function,
            superclass,
            superclass_type,
            method_kind,
            compared_by_equality,
            || {
                subclass_override_type.assignability_error_context(
                    db,
                    env,
                    superclass_override_type,
                )
            },
        );

        liskov_check_complete = true;
    }

    if !subclass_overrides_superclass_declaration && !has_dynamic_superclass {
        if has_typeddict_in_mro {
            if !KnownClass::TypedDictFallback
                .to_instance(db, env)
                .member(db, env, &member.name)
                .place
                .is_undefined()
            {
                subclass_overrides_superclass_declaration = true;
            }
        } else if class_kind == Some(CodeGeneratorKind::NamedTuple) {
            if !KnownClass::NamedTupleFallback
                .to_instance(db, env)
                .member(db, env, &member.name)
                .place
                .is_undefined()
            {
                subclass_overrides_superclass_declaration = true;
            }
        }
    }

    if let Some(target) = missing_override_target
        && first_reachable_definition.kind(db).is_function_def()
    {
        check_missing_overrides(context, member, class_scope, target);
    }

    if !subclass_overrides_superclass_declaration
        && !has_dynamic_superclass
        && changed_visibility.is_none()
        && (
            // accessing `.kind()` here is fine as `definition`
            // will always be a definition in the file currently being checked
            first_reachable_definition.kind(db).is_function_def()
        )
    {
        // a member whose visibility was already reported as narrowed is not also
        // told that it overrides nothing: it is the narrowing that stopped it
        check_explicit_overrides(context, member, class_scope, class);
    }

    if let Some((superclass, superclass_method)) = overridden_final_method {
        report_overridden_final_method(
            context,
            &member.name,
            *first_reachable_definition,
            member.ty,
            superclass,
            class,
            &superclass_method,
        );
    }

    if let Some((superclass, superclass_definition)) = overridden_final_variable {
        report_overridden_final_variable(
            context,
            &member.name,
            *first_reachable_definition,
            superclass,
            class,
            superclass_definition,
        );
    }
}

/// Look up `__new__` on the class so generated and decorated callables retain `cls`
/// until they are bound for the override comparison. Hashing ignores instance storage
/// and binds descriptors on the class, as for implicit calls to `__hash__`.
fn lookup_override_member<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: ClassType<'db>,
    name: &Name,
) -> PlaceAndQualifiers<'db> {
    if name == "__new__" {
        class.class_member(db, env, name, MemberLookupPolicy::default())
    } else if name == "__hash__" {
        Type::instance(db, env, class).member_lookup_with_policy(
            db,
            env,
            name,
            MemberLookupPolicy::NO_INSTANCE_FALLBACK,
        )
    } else {
        Type::instance(db, env, class).member(db, env, name)
    }
}

/// Resolve `__new__` descriptors and normalize callable objects before binding the
/// constructor's implicit `cls`. This consumes a classmethod's bound `cls` or a
/// callable instance's `__call__` receiver first, as for constructor calls.
fn bind_new_for_override<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: ClassType<'db>,
    name: &Name,
    ty: Type<'db>,
) -> Type<'db> {
    if name != "__new__" {
        return ty;
    }
    let receiver = Type::from(class);
    let instance_of_class = Type::instance(db, env, class);
    let Some(callables) = receiver
        .resolve_dunder_new_callable(db, env, Place::bound(ty))
        .ignore_possibly_undefined()
        .and_then(|ty| ty.try_upcast_to_callable(db, env))
    else {
        return ty;
    };
    // Overloads specialized for other subclasses do not constrain this override.
    // Compare call signatures independently of descriptor behavior.
    callables
        .map(|callable| callable.bind_self(db, env, receiver, instance_of_class))
        .to_type(db, env)
}

/// Returns whether the selected inherited method already violates this ancestor's contract.
///
/// The parent can inherit the method without defining an override. Its hierarchy may already
/// combine conflicting contracts that are absent from the method-defining class's hierarchy.
fn is_inherited_method_violation<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    bases: &[ClassBase<'db>],
    method_owner: ClassType<'db>,
    superclass: ClassType<'db>,
    superclass_type: Type<'db>,
    name: &Name,
) -> bool {
    // An earlier MRO entry can select a different method in its own hierarchy. Check each
    // ancestor that inherits the method actually selected by the child's MRO.
    bases
        .iter()
        .filter_map(|base| base.into_class())
        .filter(|parent| {
            parent
                .iter_mro(db)
                .any(|base| base == ClassBase::Class(method_owner))
        })
        .any(|parent| {
            let Place::Defined(DefinedPlace {
                ty: parent_type, ..
            }) = lookup_override_member(db, env, parent, name).place
            else {
                return false;
            };
            // An inherited violation belongs to the parent's own receiver domain.
            let parent_type = bind_new_for_override(db, env, parent, name, parent_type);
            let superclass_type = bind_new_for_override(db, env, parent, name, superclass_type);
            if is_assignable_method_override(db, env, name, parent_type, superclass_type) {
                return false;
            }

            // Check the parent's own specializations: a valid override of `Base[Any]` can become
            // invalid when the child also inherits `Base[int]`. Include implicit ancestors such
            // as `object` and explicit inheritance paths for specializations omitted from the MRO.
            parent
                .iter_mro(db)
                .skip(1)
                .filter_map(ClassBase::into_class)
                .chain(parent.iter_explicit_ancestors(db, env).skip(1))
                .filter(|ancestor| ancestor.class_literal(db) == superclass.class_literal(db))
                .any(|ancestor| {
                    let Place::Defined(DefinedPlace {
                        ty: ancestor_type, ..
                    }) = lookup_override_member(db, env, ancestor, name).place
                    else {
                        return false;
                    };
                    !is_assignable_method_override(
                        db,
                        env,
                        name,
                        parent_type,
                        bind_new_for_override(db, env, parent, name, ancestor_type),
                    )
                })
        })
}

/// Checks whether a method override preserves its superclass method's callable domain.
///
/// An explicitly annotated superclass receiver can restrict a method to a subset of subclass
/// receivers. Bind both methods to that common receiver domain before comparing their signatures.
///
/// ```python
/// from typing import Protocol
///
/// class HasValue(Protocol):
///     value: int
///
/// class Mixin:
///     def method(self: HasValue) -> None: ...
///
/// class Sub(Mixin):
///     def method(self: HasValue) -> None: ...
/// ```
fn is_assignable_method_override<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    name: &Name,
    subclass_type: Type<'db>,
    superclass_type: Type<'db>,
) -> bool {
    method_override_types(db, env, name, subclass_type, superclass_type).is_some_and(
        |OverrideTypes {
             subclass,
             superclass,
             ..
         }| subclass.is_assignable_to(db, env, superclass),
    )
}

/// An override and the method it overrides, as the callables an override check compares.
struct OverrideTypes<'db> {
    subclass: Type<'db>,
    superclass: Type<'db>,
    /// basedpython: the override is an `__eq__` or `__ne__` that takes only some operands, or
    /// hands some back, read as the comparison sees it
    /// ([`CallableType::as_compared_by_equality`])
    compared_by_equality: bool,
}

/// basedpython: whether an override of a method that asserts something has nothing but its type to
/// say it establishes the assertion
///
/// the function a `def` of this name in the class body defines has its body checked against what
/// it inherits, as long as every assertion it inherits lines up with one of its parameters — a
/// `staticmethod` overriding an instance method has no receiver for an assertion about one. any
/// other function — one defined elsewhere and assigned, or one a decorator hands back in place of
/// the `def` — has only its type. whether the method override rule would compare that type too is
/// beside the point: that rule passes over some names and can be switched off, and an assertion
/// left unestablished narrows wrongly either way. a member whose value on an instance cannot be
/// called at all — `check = None` — never returns from a call, so it leaves nothing unestablished
fn is_checked_by_type_alone<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    name: &Name,
    member_type: Type<'db>,
    type_on_instance: Type<'db>,
    definition: Definition<'db>,
) -> bool {
    match member_type {
        Type::FunctionLiteral(function) => !is_body_checked(db, env, name, function, definition),
        _ => may_be_called(db, env, type_on_instance),
    }
}

/// basedpython: whether `function` is what a `def` of `name` in the class body that `definition`
/// is in defines, with every assertion it inherits lined up with one of its parameters
fn is_body_checked<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    name: &Name,
    function: FunctionType<'db>,
    definition: Definition<'db>,
) -> bool {
    if function.name(db) != name || function.definition(db).scope(db) != definition.scope(db) {
        return false;
    }
    let literal = function.literal(db).last_definition;
    let signature = literal.raw_signature(db, ReturnCallableTypeVarScope::Public);
    let (_, complete) = literal.inherited_assertions(db, env, signature.parameters());
    complete
}

/// basedpython: report an override that is not a `def` — a `lambda`, a decorated wrapper, a
/// `partial` — of a method that asserts something, unless it carries the same assertions
///
/// a call through the base narrows by what the base asserts, and what it is called on may be an
/// instance of the subclass, so the override has to establish it too. a `def` has its body
/// checked against what it inherits; anything else only has its type, so that type has to be one
/// the base's method is assignable from, assertions and all:
///
/// ```python
/// class B:
///     x: int | None = None
///     def check(self):
///         assert self.x is not None
///
/// class D(B):
///     check = lambda self: None  # establishes nothing `B.check` asserts
/// ```
#[expect(clippy::too_many_arguments)]
fn check_assertions_of_callable_override<'db>(
    context: &InferContext<'db, '_>,
    class: ClassType<'db>,
    name: &Name,
    member_type: Type<'db>,
    definition: Definition<'db>,
    superclass: ClassType<'db>,
    superclass_type: Type<'db>,
    type_on_subclass_instance: Type<'db>,
) -> bool {
    let db = context.db();
    let env = &context.program_environment();
    let superclass_function = match superclass_type {
        Type::FunctionLiteral(function) => function,
        Type::BoundMethod(bound_method) => match bound_method.function(db) {
            Some(function) => function,
            None => return false,
        },
        _ => return false,
    };
    if !asserts_anything(db, superclass_function)
        || !is_checked_by_type_alone(
            db,
            env,
            name,
            member_type,
            type_on_subclass_instance,
            definition,
        )
    {
        return false;
    }
    let Some(OverrideTypes {
        subclass: subclass_override_type,
        superclass: superclass_override_type,
        ..
    }) = method_override_types(
        db,
        env,
        name,
        bind_new_for_override(db, env, class, name, type_on_subclass_instance),
        bind_new_for_override(db, env, class, name, superclass_type),
    )
    else {
        return false;
    };
    if subclass_override_type.is_assignable_to(db, env, superclass_override_type) {
        return false;
    }
    let Some(builder) = context.report_lint(
        &UNESTABLISHED_ASSERTION_GUARD,
        definition.focus_range(db, context.module()),
    ) else {
        return false;
    };
    // a decorated `def` is whatever its decorators returned, which need not run the body it was
    // given: `functools.cache` hands back an earlier result without running it again
    let what = match member_type {
        Type::FunctionLiteral(function)
            if function.name(db) == name
                && function.definition(db).scope(db) == definition.scope(db) =>
        {
            "is not bound the way a method it overrides is"
        }
        _ if matches!(definition.kind(db), DefinitionKind::Function(_)) => {
            "is what its decorators return rather than the `def` they were given"
        }
        Type::FunctionLiteral(_) => "is a function defined elsewhere",
        _ => "is not a `def`",
    };
    let mut diagnostic = builder.into_diagnostic(format_args!(
        "`{class}.{name}` {what}, so nothing checks that it establishes what \
         `{superclass}.{name}`, which it overrides, asserts",
        class = class.name(db),
        superclass = superclass.name(db),
    ));
    subclass_override_type
        .assignability_error_context(db, env, superclass_override_type)
        .attach_to(db, env, &mut diagnostic);
    true
}

/// basedpython: an `__eq__` or `__ne__` override that hands back an operand it doesn't take is
/// read as `==` and `!=` see it, so it may narrow its operand
/// ([`CallableType::as_compared_by_equality`]).
fn method_override_types<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    name: &Name,
    subclass_type: Type<'db>,
    superclass_type: Type<'db>,
) -> Option<OverrideTypes<'db>> {
    let mut compared_by_equality = false;
    let (subclass_type, superclass_type) = match (subclass_type, superclass_type) {
        (Type::BoundMethod(subclass_method), Type::BoundMethod(superclass_method))
            if let Some(superclass_signature) = superclass_method.unbound_signatures(db) =>
        {
            let explicit_receiver = match superclass_signature.overloads.as_slice() {
                [signature] => signature
                    .parameters()
                    .get(0)
                    .filter(|parameter| parameter.is_positional() && !parameter.inferred_annotation)
                    .map(Parameter::annotated_type),
                // TODO: Compare overloaded mixin methods within each overload's explicit receiver
                // domain. Binding them directly to the concrete subclass can filter out applicable
                // overloads when the subclass does not itself satisfy the receiver protocol.
                _ => None,
            };

            let typing_self_type = subclass_method.typing_self_type(db);
            let receiver =
                explicit_receiver.map_or(subclass_method.self_instance(db), |receiver| {
                    let receiver = receiver.bind_self_typevars(db, env, typing_self_type);
                    IntersectionType::from_elements(
                        db,
                        env,
                        [subclass_method.self_instance(db), receiver],
                    )
                });

            // Both signatures describe calls on the subclass. In particular, inherited `Self`
            // annotations refer to the subclass even when the receiver is implicitly annotated.
            let subclass_callables =
                subclass_method.callables_with_receiver(db, env, receiver, typing_self_type)?;
            let subclass_callables = if matches!(name.as_str(), "__eq__" | "__ne__")
                && subclass_method
                    .function(db)
                    .is_some_and(|function| hands_back_untaken_operands(db, function))
            {
                subclass_callables.map(|callable| {
                    callable
                        .as_compared_by_equality(db, env)
                        .inspect(|_| compared_by_equality = true)
                        .unwrap_or(callable)
                })
            } else {
                subclass_callables
            };
            (
                subclass_callables.to_type(db, env),
                superclass_method
                    .callables_with_receiver(db, env, receiver, typing_self_type)?
                    .to_type(db, env),
            )
        }
        _ => (subclass_type, superclass_type),
    };

    let superclass_callable = superclass_type
        .try_upcast_to_callable(db, env)?
        .map(|callable| callable.into_regular(db));

    Some(OverrideTypes {
        subclass: subclass_type,
        superclass: superclass_callable.to_type(db, env),
        compared_by_equality,
    })
}

/// Whether an attribute declaration is a class variable or an instance variable.
#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq, get_size2::GetSize)]
pub(super) enum VariableKind {
    /// A variable annotated with `ClassVar`.
    Class,
    /// An instance variable, including an unannotated class-body assignment.
    Instance,
}

impl VariableKind {
    /// Returns the wording used for this variable kind in diagnostics.
    const fn description(self) -> &'static str {
        match self {
            VariableKind::Class => "class variable",
            VariableKind::Instance => "instance variable",
        }
    }
}

/// Returns the variable kind for a superclass member, preserving inherited `ClassVar` declarations
/// through unannotated class-body assignments.
///
/// For example, `Intermediate.x = 1` inherits the pure-class-variable declaration from `Base`, so
/// `Sub.x: ClassVar[int]` should not be reported as overriding an instance variable:
///
/// ```python
/// from typing import ClassVar
///
/// class Base:
///     x: ClassVar[int]
///
/// class Intermediate(Base):
///     x = 1
///
/// class Sub(Intermediate):
///     x: ClassVar[int] = 2
/// ```
#[allow(clippy::needless_pass_by_value)]
#[salsa::tracked(returns(copy), heap_size=ruff_memory_usage::heap_size)]
pub(super) fn effective_superclass_variable_kind<'db>(
    db: &'db dyn Db,
    superclass: ClassType<'db>,
    name: Name,
) -> Option<VariableKind> {
    let env = &ProgramEnvironment::from_file(superclass.class_literal(db).program_file(db));
    let inherited_variable_kind = || {
        superclass
            .iter_mro(db)
            .skip(1)
            .filter_map(ClassBase::into_class)
            .find_map(|base| effective_superclass_variable_kind(db, base, name.clone()))
    };

    let (superclass_literal, superclass_specialization) = superclass.static_class_literal(db)?;
    let superclass_scope = superclass_literal.body_scope(db);
    let superclass_symbol_table = place_table(db, superclass_scope);
    let superclass_symbol_id = superclass_symbol_table.symbol_id(&name);

    let has_own_member = if let Some(id) = superclass_symbol_id {
        let superclass_symbol = superclass_symbol_table.symbol(id);
        superclass_symbol.is_bound() || superclass_symbol.is_declared()
    } else {
        superclass_literal
            .own_synthesized_member(db, env, superclass_specialization, None, &name)
            .is_some()
    };

    if has_own_member {
        // Method definitions and properties are not instance-variable declarations. Check the symbol
        // definition before class/instance member lookup can erase that distinction. For example,
        // resolving an abstract `@property def f(self) -> int` through instance-member lookup would
        // make it look like an instance variable of type `int`, causing this rule to report
        // `f: ClassVar[int]` as an invalid attribute override even though the superclass member is not
        // an instance-attribute declaration.
        if superclass_symbol_id.is_some_and(|id| is_function_definition(db, superclass_scope, id)) {
            return inherited_variable_kind();
        }

        let class_member = superclass.own_class_member(db, env, None, &name).inner;

        // Final attributes have their own override rule and diagnostic. Treating them as class
        // variables here would report both diagnostics for the same override.
        if class_member.qualifiers.contains(TypeQualifiers::FINAL) {
            return inherited_variable_kind();
        }

        let superclass_variable_kind = variable_kind(
            db,
            env,
            class_member,
            superclass.own_instance_member(db, env, &name).inner,
        );

        if superclass_variable_kind == Some(VariableKind::Instance)
            && superclass_symbol_id.is_some_and(|id| {
                symbol_definition(db, superclass_scope, id).is_some_and(|definition| {
                    matches!(
                        definition.kind(db),
                        DefinitionKind::Assignment(_) | DefinitionKind::AugmentedAssignment(_)
                    )
                })
            })
            && inherited_variable_kind() == Some(VariableKind::Class)
        {
            return Some(VariableKind::Class);
        }

        if superclass_variable_kind.is_some() {
            return superclass_variable_kind;
        }
    }

    inherited_variable_kind()
}

/// Salsa-tracked query to check whether any of the definitions of a symbol
/// in a superclass scope are function definitions.
///
/// We need to know this for compatibility with pyright and mypy, neither of which emit an error
/// on `C.f` here:
///
/// ```python
/// from typing import final
///
/// class A:
///     @final
///     def f(self) -> None: ...
///
/// class B:
///     f = A.f
///
/// class C(B):
///     def f(self) -> None: ...  # no error here
/// ```
///
/// This is a Salsa-tracked query because it has to look at the AST node for the definition,
/// which might be in a different Python module. If this weren't a tracked query, we could
/// introduce cross-module dependencies and over-invalidation.
#[salsa::tracked(returns(copy), heap_size=ruff_memory_usage::heap_size)]
fn is_function_definition<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
    symbol: ScopedSymbolId,
) -> bool {
    use_def_map(db, scope)
        .end_of_scope_symbol_bindings(symbol)
        .filter_map(|binding| binding.binding.definition())
        .any(|definition| definition.kind(db).is_function_def())
}

/// Salsa-tracked query to check whether a symbol in a superclass scope is
/// declared with the basedpython valueless `let` marker.
///
/// A valueless `let x: T` lowers to a `Final` qualifier so the attribute is
/// read-only, but — unlike an explicit `Final`/`final` — it models a read-only
/// *property*, which subclasses are allowed to override. We therefore exclude
/// `let`-declared members from the `override-of-final-variable` check.
///
/// This is a Salsa-tracked query for the same reason as [`is_function_definition`]:
/// it inspects the declaration's AST node, which might live in another module.
#[salsa::tracked(heap_size=ruff_memory_usage::heap_size)]
fn is_let_declaration<'db>(db: &'db dyn Db, scope: ScopeId<'db>, symbol: ScopedSymbolId) -> bool {
    let module = parsed_module(db, scope.program_file(db).python_file(db)).load(db);
    use_def_map(db, scope)
        .end_of_scope_symbol_declarations(symbol)
        .filter_map(|declaration| declaration.declaration.definition())
        .any(|definition| {
            let DefinitionKind::AnnotatedAssignment(assignment) = definition.kind(db) else {
                return false;
            };
            // with or without an initializer: `let` is read-only but stays open to
            // subclasses, so it is exempt from the override-of-final check
            is_let_marker(assignment.annotation(&module))
        })
}

/// Whether `annotation` is the synthetic basedpython `let` marker (`__let__` or
/// `__let__[T]`), which the forward transform emits for a `let` declaration.
fn is_let_marker(annotation: &ast::Expr) -> bool {
    match annotation {
        ast::Expr::Name(name) => is_let_marker_id(name.id.as_str()),
        ast::Expr::Subscript(subscript) => {
            matches!(subscript.value.as_ref(), ast::Expr::Name(name) if is_let_marker_id(name.id.as_str()))
        }
        _ => false,
    }
}

/// Returns the variable kind for an attribute if it should participate in `ClassVar` override checks.
fn variable_kind<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class_member: PlaceAndQualifiers<'db>,
    instance_member: PlaceAndQualifiers<'db>,
) -> Option<VariableKind> {
    if class_member.is_class_var() || instance_member.is_class_var() {
        return Some(VariableKind::Class);
    }

    // A `Final` attribute behaves like a class variable, but final overrides are diagnosed by
    // `override-of-final-variable` instead of this rule.
    if class_member.qualifiers.contains(TypeQualifiers::FINAL) {
        return None;
    }

    // A method definition is a descriptor in the class body, not an instance variable declaration,
    // even though instance lookup binds it as a method. It should therefore not participate in the
    // class-variable vs. instance-variable declaration check. For example, `Sub.f` here is a
    // descriptor stored on the class, not an instance attribute:
    //
    // ```python
    // class Base:
    //     f: ClassVar[int]
    //
    // class Sub(Base):
    //     def f(self) -> int: ...
    // ```
    if let Place::Defined(DefinedPlace { ty, .. }) = class_member.place {
        let alternatives = ty
            .as_union()
            .map_or(std::slice::from_ref(&ty), |union| union.elements(db));
        if alternatives
            .iter()
            .all(|ty| matches!(ty, Type::FunctionLiteral(_) | Type::PropertyInstance(_)))
        {
            return None;
        }
    }

    // Descriptor values are not normal instance variables: lookup calls `__get__`, so the value
    // exposed through an instance can differ from the value stored on the class. For example,
    // `attr = property(lambda self: 1)` installs a descriptor value, so `C().attr` exposes the
    // getter return type instead of the `property` object. By contrast, `attr: Descriptor` only
    // annotates an instance attribute; the annotated type having `__get__` does not make `C.attr`
    // a descriptor value.
    if let Place::Defined(DefinedPlace {
        ty: class_member_ty,
        origin: TypeOrigin::Inferred,
        ..
    }) = class_member.place
        && class_member_ty
            .class_member(db, env, "__get__")
            .place
            .ignore_possibly_undefined()
            .is_some()
    {
        return None;
    }

    Some(VariableKind::Instance)
}

/// Returns the definition to use as the secondary annotation for an overridden symbol.
fn symbol_definition<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
    symbol: ScopedSymbolId,
) -> Option<Definition<'db>> {
    let use_def_map = use_def_map(db, scope);
    use_def_map
        .end_of_scope_symbol_declarations(symbol)
        .find_map(|declaration| declaration.declaration.definition())
        .or_else(|| {
            use_def_map
                .end_of_scope_symbol_bindings(symbol)
                .find_map(|binding| binding.binding.definition())
        })
}

/// Reports an invalid override between a class variable and an instance variable.
fn report_invalid_attribute_override<'db>(
    context: &InferContext<'db, '_>,
    member: &Name,
    subclass_definition: Definition<'db>,
    superclass: ClassType<'db>,
    superclass_definition: Option<Definition<'db>>,
    subclass_kind: VariableKind,
    superclass_kind: VariableKind,
) {
    let db = context.db();

    let Some(builder) = context.report_lint(
        &INVALID_ATTRIBUTE_OVERRIDE,
        subclass_definition.focus_range(db, context.module()),
    ) else {
        return;
    };

    let superclass_name = superclass.name(db);
    let superclass_member = format!("{superclass_name}.{member}");
    let subclass_kind = subclass_kind.description();
    let superclass_kind = superclass_kind.description();

    let mut diagnostic =
        builder.into_diagnostic(format_args!("Invalid override of attribute `{member}`"));
    diagnostic.set_primary_annotation_message(format_args!(
        "{subclass_kind} cannot override {superclass_kind} `{superclass_member}`"
    ));
    diagnostic.info("This violates the Liskov Substitution Principle");

    if let Some(superclass_definition) = superclass_definition
        && superclass_definition.file(db) == context.file()
    {
        diagnostic.annotate(
            Annotation::secondary(
                context.span(superclass_definition.focus_range(db, context.module())),
            )
            .message(format_args!(
                "{superclass_kind} `{superclass_member}` declared here"
            )),
        );
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum MethodKind<'db> {
    Synthesized(CodeGeneratorKind<'db>),
    #[default]
    NotSynthesized,
}

/// basedpython: the declaration `class` makes of `name` in its own body, if it
/// makes one — its qualifiers and the type it declares.
fn own_member<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: ClassType<'db>,
    name: &str,
) -> Option<(TypeQualifiers, Type<'db>)> {
    let mut member = class.own_instance_member(db, env, name);
    if member.is_undefined() {
        member = class.own_class_member(db, env, None, name);
    }
    Some((member.qualifiers(), member.ignore_possibly_undefined()?))
}

/// basedpython: the visibility keyword `class`'s own body declares `name` with,
/// `Public` when it writes none or does not declare the member at all
fn own_member_visibility(db: &dyn Db, class: ClassType<'_>, name: &str) -> MemberVisibility {
    class
        .class_literal(db)
        .as_static()
        .and_then(|literal| literal.member_visibilities(db).get(name).copied())
        .unwrap_or_default()
}

/// basedpython: whether `class`'s member `name` is private to it — declared
/// `private`, or spelled with the leading double underscore python mangles
fn is_private_to(db: &dyn Db, class: ClassType<'_>, name: &str) -> bool {
    own_member_visibility(db, class, name) == MemberVisibility::Private || is_mangled_private(name)
}

/// basedpython: the name a member written `name` and declared with `visibility`
/// is emitted under
fn emitted_name(name: &str, visibility: MemberVisibility) -> String {
    ruff_python_stdlib::basedpython::visibility_rename(name, visibility.name_prefix())
        .unwrap_or_else(|| name.to_owned())
}

/// basedpython: the nearest superclass of `class` that declares `name`, and the
/// visibility keyword it declares it with
fn inherited_member_visibility<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: ClassType<'db>,
    name: &str,
) -> Option<(ClassType<'db>, MemberVisibility)> {
    class
        .iter_mro(db)
        .skip(1)
        .filter_map(ClassBase::into_class)
        .find(|superclass| own_member(db, env, *superclass, name).is_some())
        .map(|superclass| (superclass, own_member_visibility(db, superclass, name)))
}

/// basedpython: reports a visibility keyword written on a member whose name the
/// class relies on at runtime — a field, an enum member — on an abstract method,
/// which a subclass could then never override, and on a name the keyword cannot
/// act on
fn check_member_visibility<'db>(
    context: &InferContext<'db, '_>,
    class: ClassType<'db>,
    class_kind: Option<CodeGeneratorKind<'db>>,
    enum_info: Option<&EnumMetadata<'db>>,
    member: &Member<'db>,
    definition: Definition<'db>,
    qualifiers: TypeQualifiers,
) {
    let db = context.db();
    let name = member.name.as_str();
    let visibility = own_member_visibility(db, class, name);
    if visibility == MemberVisibility::Public {
        return;
    }
    let renamed =
        ruff_python_stdlib::basedpython::visibility_rename(name, visibility.name_prefix());
    let focus = definition.focus_range(db, context.module());
    let class_name = class.name(db);

    // a keyword that cannot act on the name. a dunder is reported where the
    // `def` is inferred
    let ineffective = if visibility == MemberVisibility::Protected
        && name.starts_with("__")
        && !name.ends_with("__")
    {
        Some(format!(
            "`protected` has no effect on `{name}`: python name-mangles it, which makes it private"
        ))
    } else if visibility == MemberVisibility::Private
        && renamed.is_some()
        && class_name.trim_start_matches('_').is_empty()
    {
        Some(format!(
            "`private` cannot hide `{name}` in `{class_name}`: python does not mangle names in a \
             class named only with underscores"
        ))
    } else {
        None
    };
    if let Some(message) = ineffective {
        if let Some(builder) =
            context.report_lint(&crate::types::diagnostic::INEFFECTIVE_PRIVATE, focus)
        {
            builder.into_diagnostic(message);
        }
        return;
    }
    if renamed.is_none() {
        return;
    }

    // a field is an annotated class-body attribute the lowering keeps annotated:
    // an untyped `private x = v` is emitted without one, which no field-collecting
    // construct reads
    let is_field = !qualifiers.contains(TypeQualifiers::CLASS_VAR)
        && match definition.kind(db) {
            DefinitionKind::AnnotatedAssignment(assignment) => {
                ruff_python_ast::helpers::DeclarationMarker::of(
                    assignment.annotation(context.module()),
                )
                .is_none_or(|(marker, _)| {
                    !matches!(
                        marker.kind,
                        ruff_python_ast::helpers::DeclarationMarkerKind::Assign
                            | ruff_python_ast::helpers::DeclarationMarkerKind::ClassVar
                            | ruff_python_ast::helpers::DeclarationMarkerKind::ClassVarAnnot
                    )
                })
            }
            _ => false,
        };
    let reason = if enum_info.is_some_and(|info| info.members.contains_key(&member.name)) {
        Some("an enum member's name is how the enum looks it up")
    } else if is_field {
        match class_kind {
            Some(CodeGeneratorKind::NamedTuple) => {
                Some("a named tuple's field cannot start with an underscore")
            }
            Some(CodeGeneratorKind::TypedDict) => {
                Some("a typed dict's key is the name it is written with")
            }
            Some(_) => Some("a field's name is its constructor's keyword"),
            None => None,
        }
    } else if visibility == MemberVisibility::Private
        && match member.ty {
            Type::FunctionLiteral(function) => {
                function.has_known_decorator(db, FunctionDecorators::ABSTRACT_METHOD)
            }
            _ => false,
        }
    {
        Some("a `private` member is renamed per class, so no subclass could ever override it")
    } else {
        None
    };
    let Some(reason) = reason else {
        return;
    };
    let Some(builder) = context.report_lint(&crate::types::diagnostic::INVALID_VISIBILITY, focus)
    else {
        return;
    };
    let mut diagnostic = builder.into_diagnostic(format_args!(
        "`{name}` cannot be `{keyword}` here",
        keyword = visibility.keyword(),
    ));
    diagnostic.info(format_args!(
        "{reason}, and `{keyword}` renames it to `{renamed}`",
        keyword = visibility.keyword(),
        renamed = renamed.unwrap_or_default(),
    ));
}

/// basedpython: reports a member of `class` that is stored under the same attribute
/// name as a different member of `class` or of a class in its MRO, because a
/// visibility keyword renamed one of them onto the other's name
///
/// ```by
/// class A:
///     def _m(self) -> int: ...
///     protected def m(self) -> int: ...  # stored as `_m`, replacing the method above
/// ```
///
/// the two are different members to the checker, but at runtime whichever the class
/// body or the MRO reaches first replaces the other. a member redeclared under its
/// own written name is an override, not a collision, unless it is `private`: a
/// private member belongs to its declaring class alone, so two classes of the same
/// name that each declare one still store both under one mangled name
fn check_emitted_name_collisions<'db>(
    context: &InferContext<'db, '_>,
    class: StaticClassLiteral<'db>,
) {
    let db = context.db();
    let env = &context.program_environment();
    let mro: Vec<ClassType<'db>> = class
        .identity_specialization(db)
        .iter_mro(db)
        .filter_map(ClassBase::into_class)
        .collect();
    let is_own = |candidate: ClassType<'db>| candidate.class_literal(db).as_static() == Some(class);
    let mut reported: FxHashSet<Name> = FxHashSet::default();

    for &declaring in &mro {
        let Some(declaring_literal) = declaring.class_literal(db).as_static() else {
            continue;
        };
        let mut restricted: Vec<(&Name, MemberVisibility)> = declaring_literal
            .member_visibilities(db)
            .iter()
            .filter(|(_, visibility)| **visibility != MemberVisibility::Public)
            .map(|(name, visibility)| (name, *visibility))
            .collect();
        restricted.sort_unstable_by_key(|(name, _)| *name);

        for (written, visibility) in restricted {
            let Some(stored) = crate::types::visibility::emitted_member_name(
                db,
                visibility,
                declaring_literal,
                written,
            ) else {
                continue;
            };
            for &other in &mro {
                if !is_own(declaring) && !is_own(other) {
                    continue;
                }
                for candidate in names_stored_as(db, other, &stored) {
                    let same_declaration = other == declaring && candidate == written.as_str();
                    if same_declaration
                        || !defines_member(db, env, other, &candidate)
                        || stored_member_name(db, other, &candidate) != stored
                    {
                        continue;
                    }
                    let other_visibility = own_member_visibility(db, other, &candidate);
                    // the same member redeclared: an override, checked as one elsewhere
                    if candidate == written.as_str()
                        && visibility != MemberVisibility::Private
                        && other_visibility != MemberVisibility::Private
                    {
                        continue;
                    }
                    let (own_name, message, info) = if is_own(declaring) {
                        (
                            written.clone(),
                            format!(
                                "`{written}` cannot be `{keyword}` here",
                                keyword = visibility.keyword()
                            ),
                            format!(
                                "`{keyword}` stores it as `{stored}`, where {other} `{candidate}` is \
                                 stored too, so one replaces the other at runtime",
                                keyword = visibility.keyword(),
                                other = if is_own(other) {
                                    "this class's".to_owned()
                                } else {
                                    format!("the base class `{}`'s", other.name(db))
                                },
                            ),
                        )
                    } else {
                        (
                            Name::new(&candidate),
                            format!(
                                "`{candidate}` replaces `{declaring}`'s `{keyword}` member \
                                 `{written}` at runtime",
                                declaring = declaring.name(db),
                                keyword = visibility.keyword(),
                            ),
                            format!(
                                "`{keyword}` stores `{declaring}.{written}` as `{stored}`, and \
                                 `{candidate}` here is stored under that name too",
                                declaring = declaring.name(db),
                                keyword = visibility.keyword(),
                            ),
                        )
                    };
                    if !reported.insert(own_name.clone()) {
                        continue;
                    }
                    let scope = class.body_scope(db);
                    let range = place_table(db, scope)
                        .symbol_id(&own_name)
                        .and_then(|symbol| symbol_definition(db, scope, symbol))
                        .map_or_else(
                            || class.header_range(db),
                            |definition| definition.focus_range(db, context.module()).range(),
                        );
                    let Some(builder) =
                        context.report_lint(&crate::types::diagnostic::INVALID_VISIBILITY, range)
                    else {
                        continue;
                    };
                    let mut diagnostic = builder.into_diagnostic(message);
                    diagnostic.info(info);
                }
            }
        }
    }
}

/// basedpython: the names a member of `class` could be written with to be stored
/// under `stored` — the name itself, the name `protected` prefixes to it, and the
/// two spellings python and `private` mangle to it in `class`
fn names_stored_as(db: &dyn Db, class: ClassType<'_>, stored: &str) -> Vec<String> {
    let mut names = vec![stored.to_owned()];
    if let Some(unprefixed) = stored.strip_prefix('_') {
        names.push(unprefixed.to_owned());
    }
    let mangle_prefix = crate::types::visibility::mangled_private_name(class.name(db), "");
    if let Some(member) = stored.strip_prefix(mangle_prefix.as_str()) {
        names.push(format!("__{member}"));
        names.push(member.to_owned());
    }
    names.sort_unstable();
    names.dedup();
    names
}

/// basedpython: whether `class`'s own body or its instances define `name`
fn defines_member<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: ClassType<'db>,
    name: &str,
) -> bool {
    !class.own_class_member(db, env, None, name).is_undefined()
        || !class.own_instance_member(db, env, name).is_undefined()
}

/// basedpython: the attribute `class`'s own member written `name` is stored
/// under at runtime — renamed by its visibility keyword, and otherwise mangled by
/// python where the name starts with two underscores
fn stored_member_name(db: &dyn Db, class: ClassType<'_>, name: &str) -> String {
    let visibility = own_member_visibility(db, class, name);
    if visibility != MemberVisibility::Public
        && let Some(literal) = class.class_literal(db).as_static()
        && let Some(renamed) =
            crate::types::visibility::emitted_member_name(db, visibility, literal, name)
    {
        return renamed;
    }
    match name.strip_prefix("__") {
        Some(member) if is_mangled_private(name) => {
            crate::types::visibility::mangled_private_name(class.name(db), member)
        }
        _ => name.to_owned(),
    }
}

/// whether a member named `name` is a constructor, or a method the constructors
/// call: `__init__`, `__new__`, `__post_init__`, `__init_subclass__`
///
/// the override checks do not hold one to the signature of the member it
/// overrides, nor ask it to be marked `@override`: a subclass's constructor
/// takes what that subclass needs
pub fn is_constructor_like_method(name: &str) -> bool {
    matches!(
        name,
        "__init__" | "__new__" | "__post_init__" | "__init_subclass__"
    )
}

bitflags! {
    /// Bitflags representing which override-related rules have been enabled.
    #[derive(Default, Debug, Copy, Clone)]
    struct OverrideRulesConfig: u16 {
        const LISKOV_METHODS = 1 << 0;
        const LISKOV_ATTRIBUTES = 1 << 1;
        const EXPLICIT_OVERRIDE = 1 << 2;
        const FINAL_METHOD_OVERRIDDEN = 1 << 3;
        const INVALID_NAMED_TUPLE = 1 << 4;
        const NAMED_TUPLE_FIELD_OVERRIDE = 1 << 5;
        const INVALID_DATACLASS = 1 << 6;
        const FINAL_VARIABLE_OVERRIDDEN = 1 << 7;
        const INVALID_ENUM_VALUE = 1 << 8;
        const MISSING_OVERRIDE_DECORATOR = 1 << 9;
        const LISKOV_PROPERTIES = 1 << 10;
        const LISKOV_MUTABLE = 1 << 11;
        const OVERRIDE_ASSERTIONS = 1 << 12;
    }
}

impl From<&InferContext<'_, '_>> for OverrideRulesConfig {
    fn from(value: &InferContext<'_, '_>) -> Self {
        let db = value.db();
        let rule_selection = db.rule_selection(value.file());

        let mut config = OverrideRulesConfig::empty();

        if rule_selection.is_enabled(LintId::of(&INVALID_METHOD_OVERRIDE)) {
            config |= OverrideRulesConfig::LISKOV_METHODS;
        }
        if rule_selection.is_enabled(LintId::of(&INVALID_ATTRIBUTE_OVERRIDE)) {
            config |= OverrideRulesConfig::LISKOV_ATTRIBUTES;
        }
        if rule_selection.is_enabled(LintId::of(&INVALID_PROPERTY_TYPE_OVERRIDE)) {
            config |= OverrideRulesConfig::LISKOV_PROPERTIES;
        }
        if rule_selection.is_enabled(LintId::of(&INVALID_MUTABLE_OVERRIDE)) {
            config |= OverrideRulesConfig::LISKOV_MUTABLE;
        }
        if rule_selection.is_enabled(LintId::of(&INVALID_EXPLICIT_OVERRIDE)) {
            config |= OverrideRulesConfig::EXPLICIT_OVERRIDE;
        }
        if rule_selection.is_enabled(LintId::of(&MISSING_OVERRIDE_DECORATOR)) {
            config |= OverrideRulesConfig::MISSING_OVERRIDE_DECORATOR;
        }
        if rule_selection.is_enabled(LintId::of(&OVERRIDE_OF_FINAL_METHOD)) {
            config |= OverrideRulesConfig::FINAL_METHOD_OVERRIDDEN;
        }
        if rule_selection.is_enabled(LintId::of(&INVALID_NAMED_TUPLE)) {
            config |= OverrideRulesConfig::INVALID_NAMED_TUPLE;
        }
        if rule_selection.is_enabled(LintId::of(&INVALID_NAMED_TUPLE_OVERRIDE)) {
            config |= OverrideRulesConfig::NAMED_TUPLE_FIELD_OVERRIDE;
        }
        if rule_selection.is_enabled(LintId::of(&INVALID_DATACLASS)) {
            config |= OverrideRulesConfig::INVALID_DATACLASS;
        }
        if rule_selection.is_enabled(LintId::of(&OVERRIDE_OF_FINAL_VARIABLE)) {
            config |= OverrideRulesConfig::FINAL_VARIABLE_OVERRIDDEN;
        }
        if rule_selection.is_enabled(LintId::of(&INVALID_ASSIGNMENT)) {
            config |= OverrideRulesConfig::INVALID_ENUM_VALUE;
        }
        if rule_selection.is_enabled(LintId::of(&UNESTABLISHED_ASSERTION_GUARD)) {
            config |= OverrideRulesConfig::OVERRIDE_ASSERTIONS;
        }

        config
    }
}

impl OverrideRulesConfig {
    const fn no_rules_enabled(self) -> bool {
        self.is_empty()
    }

    const fn check_method_liskov_violations(self) -> bool {
        self.contains(OverrideRulesConfig::LISKOV_METHODS)
    }

    const fn check_attribute_liskov_violations(self) -> bool {
        self.contains(OverrideRulesConfig::LISKOV_ATTRIBUTES)
    }

    const fn check_attribute_type_violations(self) -> bool {
        self.intersects(
            Self::LISKOV_ATTRIBUTES
                .union(Self::LISKOV_PROPERTIES)
                .union(Self::LISKOV_MUTABLE),
        )
    }

    const fn check_liskov_violations(self) -> bool {
        self.check_method_liskov_violations() || self.check_attribute_type_violations()
    }

    /// basedpython: whether an override that is not a `def` is checked against what the method
    /// it overrides asserts
    const fn check_override_assertions(self) -> bool {
        self.contains(OverrideRulesConfig::OVERRIDE_ASSERTIONS)
    }

    const fn check_final_method_overridden(self) -> bool {
        self.contains(OverrideRulesConfig::FINAL_METHOD_OVERRIDDEN)
    }

    const fn check_missing_overrides(self) -> bool {
        self.contains(OverrideRulesConfig::MISSING_OVERRIDE_DECORATOR)
    }

    const fn check_invalid_named_tuple_definitions(self) -> bool {
        self.contains(OverrideRulesConfig::INVALID_NAMED_TUPLE)
    }

    const fn check_invalid_named_tuple_field_overrides(self) -> bool {
        self.contains(OverrideRulesConfig::NAMED_TUPLE_FIELD_OVERRIDE)
    }

    const fn check_invalid_dataclasses(self) -> bool {
        self.contains(OverrideRulesConfig::INVALID_DATACLASS)
    }

    const fn check_final_variable_overridden(self) -> bool {
        self.contains(OverrideRulesConfig::FINAL_VARIABLE_OVERRIDDEN)
    }
}

fn check_explicit_overrides<'db>(
    context: &InferContext<'db, '_>,
    member: &Member<'db>,
    subclass_scope: ScopeId<'db>,
    class: ClassType<'db>,
) {
    let db = context.db();
    let Some(definition) = invalid_explicit_override_definition(context, member, subclass_scope)
    else {
        return;
    };

    let Some(builder) = context.report_lint(&INVALID_EXPLICIT_OVERRIDE, definition.focus_range)
    else {
        return;
    };
    let mut diagnostic = builder.into_diagnostic(format_args!(
        "Method `{}` is decorated with `@override` but does not override anything",
        member.name
    ));
    if let Some(decorator_span) = definition.focus_override_decorator_span {
        diagnostic.annotate(Annotation::secondary(decorator_span));
    }
    diagnostic.info(format_args!(
        "No `{member}` definitions were found on any superclasses of `{class}`",
        member = member.name,
        class = class.name(db)
    ));
}

/// Facts extracted for one local definition of the member under analysis.
#[derive(Debug)]
struct LocalOverrideDefinition {
    /// Range to use as the primary diagnostic location.
    ///
    /// This is usually the function name. For an overloaded function, it points to the
    /// implementation in a source file, or the first overload in a stub.
    focus_range: FileRange,
    /// Whether any overload or implementation in this local function has `@override`.
    ///
    /// `invalid-explicit-override` treats `@override` as explicit even when it appears on a
    /// non-focused overload, for example on the first overload in a source file where the
    /// diagnostic itself points at the implementation.
    any_definition_has_override_decorator: bool,
    /// Whether the definition selected as the diagnostic target has `@override`.
    ///
    /// `missing-override-decorator` uses this instead of `any_definition_has_override_decorator`
    /// so that a misplaced `@override` on another overload still reports an error on the
    /// implementation.
    focus_definition_has_override_decorator: bool,
    /// Span of the `@override` decorator on the focused definition, if present.
    ///
    /// This lets `invalid-explicit-override` underline the decorator separately from the function
    /// name. It is absent when only a non-focused overload has `@override`.
    focus_override_decorator_span: Option<Span>,
}

impl LocalOverrideDefinition {
    fn from_function<'db>(
        db: &'db dyn Db,
        function: FunctionType<'db>,
        in_stub: bool,
        module: &ParsedModuleRef,
    ) -> Self {
        let focus_definition = overriding_definition(db, function, in_stub);

        Self {
            focus_range: focus_definition.focus_range(db, module),
            any_definition_has_override_decorator: function
                .has_known_decorator(db, FunctionDecorators::OVERRIDE),
            focus_definition_has_override_decorator: focus_definition
                .has_known_decorator(db, FunctionDecorators::OVERRIDE),
            focus_override_decorator_span: focus_definition
                .find_known_decorator_span(db, KnownFunction::Override),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct MissingOverrideTarget<'db> {
    superclass: ClassType<'db>,
    /// The source definition for the overridden superclass member, if one is available.
    definition: Option<Definition<'db>>,
}

impl<'db> MissingOverrideTarget<'db> {
    fn for_superclass(
        db: &'db dyn Db,
        superclass: ClassType<'db>,
        superclass_symbol: Option<(ScopeId<'db>, ScopedSymbolId)>,
    ) -> Self {
        let definition = superclass_symbol.and_then(|(scope, id)| symbol_definition(db, scope, id));

        Self {
            superclass,
            definition,
        }
    }
}

fn check_missing_overrides<'db>(
    context: &InferContext<'db, '_>,
    member: &Member<'db>,
    subclass_scope: ScopeId<'db>,
    target: MissingOverrideTarget<'db>,
) {
    let db = context.db();

    let MissingOverrideTarget {
        superclass,
        definition: superclass_definition,
    } = target;
    let superclass_name = superclass.name(db);
    let superclass_member = format!("{superclass_name}.{}", member.name);
    let override_module =
        if context.program_environment().python_version(db) >= PythonVersion::PY312 {
            "typing"
        } else {
            "typing_extensions"
        };
    for definition in extract_local_override_definitions(context, member, subclass_scope)
        .into_iter()
        .filter(|definition| !definition.focus_definition_has_override_decorator)
    {
        let Some(builder) =
            context.report_lint(&MISSING_OVERRIDE_DECORATOR, definition.focus_range)
        else {
            continue;
        };

        let mut diagnostic = builder.into_diagnostic(format_args!(
            "Method `{}` overrides `{superclass_member}` but is not decorated with `@override`",
            member.name
        ));
        diagnostic.info(format_args!(
            "Decorate the method with `@{override_module}.override` to make the override explicit"
        ));

        if let Some(superclass_definition) = superclass_definition
            && superclass_definition.file(db) == context.file()
        {
            diagnostic.annotate(
                Annotation::secondary(
                    context.span(superclass_definition.focus_range(db, context.module())),
                )
                .message(format_args!("`{superclass_member}` defined here")),
            );
        }
    }
}

fn invalid_explicit_override_definition<'db>(
    context: &InferContext<'db, '_>,
    member: &Member<'db>,
    subclass_scope: ScopeId<'db>,
) -> Option<LocalOverrideDefinition> {
    extract_local_override_definitions(context, member, subclass_scope)
        .into_iter()
        .find(|definition| definition.any_definition_has_override_decorator)
}

fn extract_local_override_definitions<'db>(
    context: &InferContext<'db, '_>,
    member: &Member<'db>,
    subclass_scope: ScopeId<'db>,
) -> smallvec::SmallVec<[LocalOverrideDefinition; 1]> {
    member
        .local_functions(context.db(), subclass_scope)
        .into_iter()
        .map(|function| {
            LocalOverrideDefinition::from_function(
                context.db(),
                function,
                context.in_stub(),
                context.module(),
            )
        })
        .collect()
}

fn overriding_definition<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
    in_stub: bool,
) -> OverloadLiteral<'db> {
    let (_, implementation) = function.overloads_and_implementation(db);
    if !in_stub && let Some(implementation) = implementation {
        implementation
    } else {
        function.first_overload_or_implementation(db)
    }
}

fn check_post_init_signature<'db>(
    context: &InferContext<'db, '_>,
    configuration: OverrideRulesConfig,
    class: ClassType<'db>,
    member: &Member<'db>,
    definition: Definition<'db>,
    policy: CodeGeneratorKind<'db>,
) {
    let db = context.db();

    if !configuration.check_invalid_dataclasses() {
        return;
    }
    if member.name != "__post_init__" {
        return;
    }
    let Some((static_class, spec)) = class.static_class_literal(db) else {
        return;
    };
    let env = &context.program_environment();

    let init_var_fields = static_class
        .fields(db, spec, policy)
        .iter()
        .filter(|(_, field)| {
            matches!(
                field.kind,
                FieldKind::Dataclass {
                    init_only: true,
                    ..
                }
            )
        });

    let first_parameter = Parameter::positional_only(Some(Name::new_static("self")))
        .with_annotated_type(Type::instance(db, env, class));

    let following_parameters = init_var_fields.map(|(name, field)| {
        Parameter::positional_only(Some(name.clone())).with_annotated_type(field.declared_ty)
    });

    let parameters =
        Parameters::standard(std::iter::chain([first_parameter], following_parameters));

    let expected_signature = CallableType::single(db, Signature::new(parameters, Type::object()));

    if member
        .ty
        .is_assignable_to(db, env, Type::Callable(expected_signature))
    {
        return;
    }

    let Some(builder) = context.report_lint(
        &INVALID_DATACLASS,
        definition.focus_range(db, context.module()),
    ) else {
        return;
    };

    let mut diagnostic = builder.into_diagnostic(format_args!(
        "Invalid `__post_init__` signature for dataclass `{}`",
        class.name(db)
    ));
    diagnostic.info(
        "`__post_init__` methods must accept all `InitVar` fields \
            as positional-only parameters",
    );
}

#[derive(Clone, Copy, Debug)]
enum EnumConstructorMethod {
    New,
    Init,
}

impl EnumConstructorMethod {
    fn name(self) -> &'static str {
        match self {
            Self::New => "__new__",
            Self::Init => "__init__",
        }
    }
}

/// Validates an enum member value against an enum constructor method signature.
///
/// The enum metaclass unpacks tuple values as positional arguments to `__new__` and `__init__`,
/// and passes non-tuple values as a single argument. This function synthesizes
/// a call with the appropriate arguments and reports a diagnostic
/// if the call would fail.
fn check_enum_member_against_constructor_method<'db>(
    context: &InferContext<'db, '_>,
    function: FunctionType<'db>,
    bound_self_type: Type<'db>,
    member_value_type: Type<'db>,
    member_name: &Name,
    definition: Definition<'db>,
    method: EnumConstructorMethod,
) {
    let db = context.db();
    let env = &context.program_environment();

    // The enum metaclass unpacks tuple values as positional args:
    //   MEMBER = (a, b, c)  →  __new__(cls, a, b, c) / __init__(self, a, b, c)
    //   MEMBER = x          →  __new__(cls, x) / __init__(self, x)
    let args: Vec<Type<'db>> = if let Type::NominalInstance(instance) = member_value_type
        && let Some(spec) = instance.tuple_spec(db, env)
    {
        if let Tuple::Fixed(fixed) = &*spec {
            fixed.all_elements().to_vec()
        } else {
            // Variable-length tuples: can't determine exact args, skip validation.
            return;
        }
    } else {
        vec![member_value_type]
    };

    let call_args = CallArguments::positional(args);
    let call_args = call_args.with_self(Some(bound_self_type));

    let constraints = ConstraintSetBuilder::new();
    let result = Type::FunctionLiteral(function)
        .bindings(db, env)
        .match_parameters(db, env, &call_args)
        .check_types(
            db,
            env,
            &constraints,
            &call_args,
            TypeContext::default(),
            &[],
        );

    if result.is_err() {
        if let Some(builder) = context.report_lint(
            &INVALID_ASSIGNMENT,
            definition.focus_range(db, context.module()),
        ) {
            let mut diagnostic = builder.into_diagnostic(format_args!(
                "Enum member `{member_name}` is incompatible with `{}`",
                method.name(),
            ));
            diagnostic.info(format_args!(
                "Expected compatible arguments for `{}`",
                Type::FunctionLiteral(function).display(db, env),
            ));
        }
    }
}

/// basedpython: whether `function` really hands back an operand outside its domain: a `.by`
/// method, which is lowered with the test, a `.py` one where the project checks that it is written
/// with it, or one a stub declares. an unchecked `.py` method that narrows its operand runs with
/// whatever python passes it, and its `==` with anything else can fail rather than fall back
fn hands_back_untaken_operands<'db>(db: &'db dyn Db, function: FunctionType<'db>) -> bool {
    let implementation = function.literal(db).last_definition;
    let file = implementation.file(db);
    let source_type = file.source_type(db);
    *tests_its_operand(db, implementation)
        && (source_type.is_stub()
            || source_type.is_basedpython()
            || db.analysis_settings(file).checked_operator_operands)
}
