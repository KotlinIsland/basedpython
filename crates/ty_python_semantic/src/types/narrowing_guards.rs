//! basedpython: resolving the place a narrowing return annotation names, at a call site.
//!
//! `def check(x: int | None) -> asserts x` names a parameter, so the place a call narrows is
//! whatever it passed for that parameter. `def ensure(self) -> asserts self.data is not None`
//! names a member of the receiver, so `h.ensure()` narrows `h.data`. A name that isn't a
//! parameter at all names a place in the calling scope.

use ruff_db::parsed::parsed_module;
use ruff_python_ast as ast;
use ruff_python_ast::name::Name;
use ty_python_core::place::{PlaceExpr, ScopedPlaceId};
use ty_python_core::place_table;
use ty_python_core::scope::{NodeWithScopeKind, ScopeId};

use crate::types::exceptions::{CallSolution, substitute_solution};
use crate::types::function::FunctionDecorators;
use crate::types::inferred_narrowing::variable_scope_of;
use crate::types::signatures::{NarrowingGuard, NarrowingGuardKind, Parameters, Signature};
use crate::types::{Type, any_over_type};
use crate::{Db, ProgramEnvironment};

/// What a guard's root name refers to at a call site.
pub(crate) enum GuardRoot<'ast> {
    /// The parameter at this index of the callee's parameters, whose argument the caller
    /// has to find.
    Parameter(usize),
    /// The receiver of a bound call, which is not among the call's arguments.
    Receiver(&'ast ast::Expr),
    /// Not a parameter of the callee: a place of that name in the calling scope.
    Scope,
}

/// Whether a bound call passes the expression it is called on as the parameter the signature
/// dropped.
///
/// A bound method does: `h.ensure()` passes `h` as `self`. A `classmethod` does not — it passes
/// the class, so a guard on `cls` says nothing about the value `h` holds, and the place `h.data`
/// is not the place `cls.data` names.
pub(crate) fn receiver_is_first_parameter<'db>(db: &'db dyn Db, callee_ty: Type<'db>) -> bool {
    match callee_ty {
        Type::BoundMethod(method) => !method.function(db).is_some_and(|function| {
            function.has_known_decorator(db, FunctionDecorators::CLASSMETHOD)
        }),
        _ => true,
    }
}

/// Resolve what `guard`'s root name refers to for this call.
pub(crate) fn guard_root<'ast, 'db>(
    guard: &NarrowingGuard<'db>,
    parameters: &Parameters<'db>,
    call: &'ast ast::ExprCall,
) -> GuardRoot<'ast> {
    // a variable of an enclosing scope, whatever parameter an override happens to name after it
    if matches!(
        guard.kind,
        NarrowingGuardKind::InferredAssertion {
            variable_scope: Some(_),
            ..
        }
    ) {
        return GuardRoot::Scope;
    }

    if let Some(index) = parameters
        .iter()
        .position(|parameter| parameter.name() == Some(&guard.name))
    {
        return GuardRoot::Parameter(index);
    }

    // A bound call consumes the first parameter as its receiver, so that parameter is gone
    // from the signature and its argument is the callee's own value: `h` in `h.ensure()`.
    if guard.root_is_first_parameter
        && let ast::Expr::Attribute(attribute) = call.func.as_ref()
    {
        return GuardRoot::Receiver(&attribute.value);
    }

    GuardRoot::Scope
}

/// The place `guard` narrows below the call-site expression its root resolved to.
pub(crate) fn narrowed_place<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
    guard: &NarrowingGuard<'db>,
    root: &ast::Expr,
) -> Option<ScopedPlaceId> {
    let place = PlaceExpr::try_from_expr_with_members(root, &guard.members)?;
    place_table(db, scope).place_id(&place)
}

/// The place `guard` narrows below `receiver`, the value a bound call was made on.
///
/// a call through `super()` is made on the value the method that calls it was: zero-argument
/// `super()` binds that method's first argument, and `super(C, obj)` binds `obj`. so an override
/// that delegates to the method it overrides establishes what that method asserts:
///
/// ```python
/// class Child(Base):
///     def check(self):
///         super().check()  # narrows `self.x` as `Base.check` asserts
/// ```
pub(crate) fn narrowed_receiver_place<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
    guard: &NarrowingGuard<'db>,
    receiver: &ast::Expr,
) -> Option<ScopedPlaceId> {
    let Some(arguments) = super_call_arguments(db, scope, receiver) else {
        return narrowed_place(db, scope, guard, receiver);
    };
    match &*arguments.args {
        [] if arguments.keywords.is_empty() => {
            let NodeWithScopeKind::Function(function) = scope.node(db) else {
                return None;
            };
            if !scope.is_method_scope(db) {
                return None;
            }
            let module = parsed_module(db, scope.program_file(db).python_file(db)).load(db);
            let first = function.node(&module).parameters.iter().next()?;
            let place = PlaceExpr::from_symbol_with_members(&first.name().id, &guard.members)?;
            place_table(db, scope).place_id(&place)
        }
        [_, object] if arguments.keywords.is_empty() => narrowed_place(db, scope, guard, object),
        _ => None,
    }
}

/// the arguments of `expr` when it is a call to the builtin `super`, which nothing in the file
/// rebinds
fn super_call_arguments<'a>(
    db: &dyn Db,
    scope: ScopeId<'_>,
    expr: &'a ast::Expr,
) -> Option<&'a ast::Arguments> {
    let call = expr.as_call_expr()?;
    let name = call.func.as_name_expr()?;
    (name.id == "super" && variable_scope_of(db, scope, &name.id).is_none())
        .then_some(&call.arguments)
}

/// The place `guard` narrows in the calling scope, for a root that is not a parameter.
pub(crate) fn narrowed_scope_place<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
    guard: &NarrowingGuard<'db>,
) -> Option<ScopedPlaceId> {
    let place = PlaceExpr::from_symbol_with_members(&guard.name, &guard.members)?;
    place_table(db, scope).place_id(&place)
}

/// A type a guard narrows by, as one call sees it: with the callee's own type parameters
/// replaced by what the call solved them to.
///
/// `def same(x: object, t: type[T]) -> x is T else False` narrows by whatever `T` is at each
/// call, so `same(v, int)` narrows `v` to `int`. Where the call solved nothing — it did not
/// bind, or nothing recorded what it solved — a callee's own `T` left in the type names no
/// type at the call site, and the guard says nothing there. A type parameter of the caller,
/// such as a `U` the caller passed on, is left as it is: it names a real type there.
pub(crate) fn guard_type_at_call<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    signature: &Signature<'db>,
    solution: Option<CallSolution<'db>>,
    ty: Type<'db>,
) -> Option<Type<'db>> {
    let ty = match solution {
        Some(CallSolution::Solved(solution)) => substitute_solution(db, env, ty, solution),
        Some(CallSolution::Unbound) | None => ty,
    };
    let Some(generic_context) = signature.generic_context else {
        return Some(ty);
    };
    let names_own_parameter = any_over_type(db, env, ty, false, |ty| {
        let Type::TypeVar(bound_typevar) = ty else {
            return false;
        };
        generic_context
            .variables(db)
            .any(|own| own.is_occurrence_of_same_parameter(db, bound_typevar))
    });
    (!names_own_parameter).then_some(ty)
}

/// The names a guard's place is made of, root first, for diagnostics.
pub(crate) fn guard_place_display(guard: &NarrowingGuard<'_>) -> String {
    std::iter::once(&guard.name)
        .chain(&guard.members)
        .map(Name::as_str)
        .collect::<Vec<_>>()
        .join(".")
}
