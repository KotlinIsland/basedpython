//! basedpython: the class attributes whose value has to be kept from binding the instance it is
//! read through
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
//! the transpiler has the runtime hold such a value apart wherever this module says one may
//! reach a class

use ruff_python_ast::name::Name;
use ruff_python_ast::{ExprAttribute, StmtClassDef, is_destructure_binder};
use ty_module_resolver::KnownModule;
use ty_python_core::{place_table, semantic_index};

use crate::Db;
use crate::place::known_module_symbol;
use crate::semantic_model::{HasType, LoweringModel};
use crate::types::infer::original_class_type;
use crate::types::{ClassLiteral, KnownClass, ProgramEnvironment, Type, TypeVarBoundOrConstraints};

/// the names `class`'s body binds that are typed as reading back the value they hold, and may hold
/// one that binds instead, in the order the body first names them
pub fn unbound_class_members(model: &LoweringModel<'_>, class: &StmtClassDef) -> Vec<Name> {
    let db = model.db();
    let env = &model.program_environment();
    let index = semantic_index(db, env.program_file_of(db, model.file()));
    let definition = index.expect_single_definition(db, class);
    let Some(literal) = original_class_type(db, definition).and_then(ClassLiteral::as_static)
    else {
        return Vec::new();
    };
    let instance = Type::instance(db, env, literal.identity_specialization(db));
    place_table(db, literal.body_scope(db))
        .symbols()
        .filter(|symbol| symbol.is_bound() && !symbol.is_global() && !symbol.is_nonlocal())
        .filter_map(|symbol| {
            let name = symbol.name();
            // dropped by the statement that binds it
            if is_destructure_binder(name) {
                return None;
            }
            let member = instance.class_member(db, env, name).place;
            may_bind_unseen(db, env, member.ignore_possibly_undefined()?).then(|| name.clone())
        })
        .collect()
}

/// whether `target`, an attribute being written, puts a value in a class where it must not bind:
/// `A.a = f` and `cls.a = f`
pub fn writes_unbound_class_member(model: &LoweringModel<'_>, target: &ExprAttribute) -> bool {
    let db = model.db();
    let env = &model.program_environment();
    let Some(object) = target.value.inferred_type(model) else {
        return false;
    };
    let name = target.attr.as_str();
    let writes = |object: Type<'_>| {
        object
            .to_instance(db, env)
            .and_then(|instance| {
                instance
                    .into_inner()
                    .class_member(db, env, name)
                    .place
                    .ignore_possibly_undefined()
            })
            .is_some_and(|member| may_bind_unseen(db, env, member))
    };
    match object.as_union_like(db) {
        Some(union) => union.elements(db).iter().any(|object| writes(*object)),
        None => writes(object),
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
