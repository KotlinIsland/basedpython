//! basedpython: the class attributes whose value may be read through an instance another way than
//! their type says
//!
//! reading a class attribute through an instance calls the `__get__` of the value's type. an
//! attribute typed as a callable declares no `__get__`, so a read of it is the value itself, and
//! a function, which is a callable too, would answer with a method bound to the instance:
//!
//! ```by
//! class A:
//!     a: (object) -> None = f
//!
//! A().a(1)  # `f(1)` as the type says, not `f(A(), 1)`
//! ```
//!
//! the other way round, a callable read as a method is made one of the instance, and an object
//! with a `__call__` alone would not be:
//!
//! ```by
//! class B:
//!     @memoize  # `-> (object) -> None`
//!     def a(self): ...
//!
//! B().a()  # passes the `B()`, whatever `memoize` returned
//! ```
//!
//! the transpiler has the runtime hold such a value apart wherever this module says one may
//! reach a class

use ruff_db::parsed::parsed_module;
use ruff_python_ast::name::Name;
use ruff_python_ast::{ExprAttribute, StmtClassDef, is_destructure_binder};
use ty_module_resolver::KnownModule;
use ty_python_core::definition::{Definition, DefinitionKind};
use ty_python_core::{place_table, semantic_index, use_def_map};

use crate::Db;
use crate::place::known_module_symbol;
use crate::semantic_model::{HasType, LoweringModel};
use crate::types::class::StaticClassLiteral;
use crate::types::context::InferContext;
use crate::types::diagnostic::MISSING_METHOD_RECEIVER;
use crate::types::infer::original_class_type;
use crate::types::{
    CallableTypeKind, ClassLiteral, KnownClass, ProgramEnvironment, Type,
    TypeVarBoundOrConstraints, binding_type,
};

/// how a read of a class attribute has to answer, where the value it holds may answer otherwise
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemberBinding {
    /// with the value itself
    Unbound,
    /// through an instance, with a method of the instance
    ToInstance,
    /// with a method of the class
    ToClass,
}

/// what a write puts in a class, where a read of it may answer otherwise than its type says
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WrittenMember {
    /// a value for an attribute that is read as the value itself
    Unbound,
    /// a method of an instance, read off a class, for an attribute that is one too
    Method,
}

/// the names `class`'s body binds that may hold a value read another way than their type says, in
/// the order the body first names them, and how each has to be read
pub fn enforced_class_members(
    model: &LoweringModel<'_>,
    class: &StmtClassDef,
) -> Vec<(Name, MemberBinding)> {
    // its methods are functions of the module, and there is no class to hold them
    if class.is_extension() {
        return Vec::new();
    }
    let db = model.db();
    let env = &model.program_environment();
    let index = semantic_index(db, env.program_file_of(db, model.file()));
    let definition = index.expect_single_definition(db, class);
    let Some(literal) = original_class_type(db, definition).and_then(ClassLiteral::as_static)
    else {
        return Vec::new();
    };
    let instance = Type::instance(db, env, literal.identity_specialization(db));
    let scope = literal.body_scope(db);
    let bindings = use_def_map(db, scope);
    let table = place_table(db, scope);
    table
        .symbols()
        .filter(|symbol| symbol.is_bound() && !symbol.is_global() && !symbol.is_nonlocal())
        .filter_map(|symbol| {
            let name = symbol.name();
            // dropped by the statement that binds it
            if is_destructure_binder(name) {
                return None;
            }
            let member = instance
                .class_member(db, env, name)
                .place
                .ignore_possibly_undefined()?;
            let binding = match promised_binding(db, member) {
                Some(binding) => {
                    let is_kept = bindings
                        .end_of_scope_symbol_bindings(table.symbol_id(name)?)
                        .filter_map(|binding| binding.binding.definition())
                        .all(|definition| binds_as_typed(model, definition, binding));
                    (!is_kept).then_some(binding)?
                }
                None => may_bind_unseen(db, env, member).then_some(MemberBinding::Unbound)?,
            };
            Some((name.clone(), binding))
        })
        .collect()
}

/// what `target`, an attribute being written, puts in a class that may be read otherwise than its
/// type says: `A.a = f` and `cls.a = f`
///
/// a value that isn't typed as a method is left to python where the attribute is one. the checker
/// takes few of those, and one it does, such as a mock, says nothing of being bound
pub fn written_class_member(
    model: &LoweringModel<'_>,
    target: &ExprAttribute,
) -> Option<WrittenMember> {
    let db = model.db();
    let env = &model.program_environment();
    let object = target.value.inferred_type(model)?;
    let name = target.attr.as_str();
    let member_of = |object: Type<'_>| {
        let member = object
            .to_instance(db, env)?
            .into_inner()
            .class_member(db, env, name)
            .place
            .ignore_possibly_undefined()?;
        promised_binding(db, member)
            .or_else(|| may_bind_unseen(db, env, member).then_some(MemberBinding::Unbound))
    };
    let members: Vec<_> = match object.as_union_like(db) {
        Some(union) => union
            .elements(db)
            .iter()
            .filter_map(|object| member_of(*object))
            .collect(),
        None => member_of(object).into_iter().collect(),
    };
    if members.contains(&MemberBinding::Unbound) {
        return Some(WrittenMember::Unbound);
    }
    let is_method = |value| promised_binding(db, value) == Some(MemberBinding::ToInstance);
    (members.contains(&MemberBinding::ToInstance)
        && target.inferred_type(model).is_some_and(is_method))
    .then_some(WrittenMember::Method)
}

/// how a callable type read as `member` says it is read, where that is more than any callable
/// says. a `def` itself is not one of these, as its type is of the function the class holds, but
/// it can be an alternative to one. a callable whose parameters are unchecked,
/// `Callable[dynamic, int]`, or unknown, `(...) -> int`, doesn't say whether the instance is among
/// them, so python decides
fn promised_binding<'db>(db: &'db dyn Db, member: Type<'db>) -> Option<MemberBinding> {
    let of_kind = |kind| match kind {
        CallableTypeKind::FunctionLike => Some(MemberBinding::ToInstance),
        CallableTypeKind::ClassMethodLike => Some(MemberBinding::ToClass),
        CallableTypeKind::StaticMethodLike => Some(MemberBinding::Unbound),
        _ => None,
    };
    match member {
        Type::Callable(callable) => of_kind(callable.kind(db)).filter(|binding| {
            *binding == MemberBinding::Unbound
                || !callable.signatures(db).overloads.iter().all(|signature| {
                    let parameters = signature.parameters();
                    parameters.is_fully_gradual() || parameters.is_fully_top()
                })
        }),
        Type::Union(union) => {
            let elements = union.elements(db);
            if elements
                .iter()
                .all(|element| matches!(element, Type::FunctionLiteral(_)))
            {
                return None;
            }
            let mut promised = elements.iter().map(|element| match element {
                Type::FunctionLiteral(_) => element.function_like_kind(db).and_then(of_kind),
                _ => promised_binding(db, *element),
            });
            let first = promised.next()??;
            promised
                .all(|binding| binding == Some(first))
                .then_some(first)
        }
        Type::TypeAlias(alias) => promised_binding(db, alias.value_type(db)),
        _ => None,
    }
}

/// basedpython: report each decorated method `class` ends up with that has no parameter for what
/// it is read through. a `def` in a class is read as a method whatever its decorators returned,
/// and one its body deletes or binds again is only the body's to read
pub(crate) fn check_method_receivers<'db>(
    context: &InferContext<'db, '_>,
    class: StaticClassLiteral<'db>,
) {
    let db = context.db();
    if !context.is_lint_enabled(&MISSING_METHOD_RECEIVER)
        || !context.file().source_type(db).is_basedpython()
    {
        return;
    }
    let env = context.program_environment();
    for (_, bindings) in use_def_map(db, class.body_scope(db)).all_end_of_scope_symbol_bindings() {
        for definition in bindings.filter_map(|binding| binding.binding.definition()) {
            let DefinitionKind::Function(function) = definition.kind(db) else {
                continue;
            };
            let function = function.node(context.module());
            let ty = binding_type(db, definition);
            let Some(decorator) = function.decorator_list.first() else {
                continue;
            };
            let Some(callable) = ty.callable_without_receiver(db) else {
                continue;
            };
            let Some(builder) = context.report_lint(&MISSING_METHOD_RECEIVER, decorator) else {
                continue;
            };
            let receiver = if callable.kind(db) == CallableTypeKind::ClassMethodLike {
                "class"
            } else {
                "instance"
            };
            let mut diagnostic = builder.into_diagnostic(format_args!(
                "Method `{}` can't take the {receiver} it is read through",
                function.name,
            ));
            let callable = Type::Callable(callable);
            diagnostic.set_primary_annotation_message(format_args!(
                "Its decorators {} `{}`, which takes no positional argument",
                if callable == ty {
                    "return"
                } else {
                    "can return"
                },
                callable.display(db, env),
            ));
        }
    }
}

/// whether `definition` is written to bind a value that is read as its type says: a `lambda` is a
/// function, and `@staticmethod` hands back what it was given. `@classmethod` is not one of these:
/// before python 3.13 it reads through the `__get__` of what it was given, which may not bind.
/// `__str__ = describe` binds the instance where `describe` is a function of the module, though the
/// attribute is typed as any method of its signature
fn binds_as_typed<'db>(
    model: &LoweringModel<'db>,
    definition: Definition<'db>,
    binding: MemberBinding,
) -> bool {
    let db = model.db();
    let module = parsed_module(db, definition.python_file(db)).load(db);
    match definition.kind(db) {
        DefinitionKind::Function(function) => function
            .node(&module)
            .decorator_list
            .first()
            .and_then(|decorator| decorator.expression.inferred_type(model))
            .is_some_and(|decorator| {
                matches!(decorator, Type::ClassLiteral(class) if matches!(
                    class.known(db),
                    Some(KnownClass::Staticmethod)
                ))
            }),
        kind => kind.value(&module).is_some_and(|value| {
            value.is_lambda_expr()
                || (binding == MemberBinding::ToInstance
                    && value.inferred_type(model).is_some_and(|value| {
                        matches!(value, Type::FunctionLiteral(_))
                            && value.function_like_kind(db) == Some(CallableTypeKind::FunctionLike)
                    }))
        }),
    }
}

/// whether an attribute read as `member` may hold a value that binds, with nothing in the type to
/// say so
fn may_bind_unseen<'db>(db: &'db dyn Db, env: &ProgramEnvironment<'db>, member: Type<'db>) -> bool {
    let alternatives: &[Type<'db>] = match member.as_union_like(db) {
        Some(union) => union.elements(db),
        None => &[member],
    };
    // a type that says how it is read is read that way. the runtime cannot tell which
    // alternative of a union it holds, so it leaves alone one that says so of any
    if alternatives.iter().any(|alternative| {
        !alternative.is_dynamic()
            && !alternative
                .class_member(db, env, "__get__")
                .place
                .is_undefined()
    }) {
        return false;
    }
    let method = KnownClass::MethodType.to_instance(db, env);
    alternatives.iter().any(|alternative| {
        // `object` and the like are as true of the bound method as of the function
        if alternative
            .class_member(db, env, "__call__")
            .place
            .is_undefined()
            && method.is_subtype_of(db, env, *alternative)
        {
            return false;
        }
        binding_callables(db, env).any(|binding| accepts(db, env, *alternative, binding))
    })
}

/// whether a `ty` may be a `binding`, the type of a callable that binds.
///
/// that the two are not disjoint would say too much: a class can inherit from both
/// `functools.partial` and nearly any other
fn accepts<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
    binding: Type<'db>,
) -> bool {
    match ty {
        // a gradual type promises nothing about the read
        Type::Dynamic(_) => false,
        Type::TypeAlias(alias) => accepts(db, env, alias.value_type(db), binding),
        // what a caller solves it to may be the callable
        Type::TypeVar(typevar) => match typevar.require_bound_or_constraints(db, env) {
            TypeVarBoundOrConstraints::UpperBound(bound) => accepts(db, env, bound, binding),
            TypeVarBoundOrConstraints::Constraints(constraints) => constraints
                .elements(db)
                .iter()
                .any(|constraint| accepts(db, env, *constraint, binding)),
        },
        // a narrowing may add what the stub of a function doesn't declare, as an attribute one
        // was found to have
        Type::Intersection(intersection) => {
            !binding.is_disjoint_from(db, env, ty)
                && intersection
                    .positive(db)
                    .iter()
                    .any(|positive| accepts(db, env, *positive, binding))
        }
        // `partial(f)` is of a type of its own, which not every `partial` is one of
        _ => binding.is_assignable_to(db, env, ty) || ty.is_assignable_to(db, env, binding),
    }
}

/// the types of the callables python itself makes bind. `partial` is one from python 3.14, and is
/// one here for every version, as a project that supports an older python runs on that too
fn binding_callables<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
) -> impl Iterator<Item = Type<'db>> {
    [
        (KnownModule::Types, "FunctionType"),
        (KnownModule::Types, "MethodDescriptorType"),
        (KnownModule::Types, "WrapperDescriptorType"),
        (KnownModule::Functools, "_lru_cache_wrapper"),
        (KnownModule::Functools, "partial"),
    ]
    .into_iter()
    .filter_map(move |(module, name)| {
        let class = known_module_symbol(db, env, module, name)
            .place
            .ignore_possibly_undefined()?;
        Some(class.to_instance(db, env)?.into_inner())
    })
}
