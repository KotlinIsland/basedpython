//! basedpython: static tracking of the exceptions a function can raise.
//!
//! Every function has an *exception set* — a [`Type`] that is the union of the
//! exception instances that can escape a call to it. `Never` means the function
//! cannot raise; a dynamic type means the set is unknown and nothing is checked
//! against it.
//!
//! A function's set is its declared `raises` clause when it has one, and
//! otherwise the set inferred from its body. Because the clause is an ordinary
//! type expression, the whole feature reuses the type system rather than adding
//! a parallel algebra: `raises Never` cannot raise, `raises A | B` is a union,
//! `raises not TypeError` is everything but that, `raises ...` opts out, and
//! "does the body stay inside the declaration?" is assignability.
//!
//! Inference is deliberately limited to what is visible in the body:
//!
//! - `raise X` and `raise X(...)`, plus bare `raise` inside a handler
//! - `assert`, which raises `AssertionError`
//! - calls to functions whose body is visible, transitively
//!
//! Everything else contributes nothing. In particular a call into a stub — the
//! standard library, any third-party dependency — raises nothing as far as this
//! analysis is concerned, until that stub carries a `raises` clause of its own.
//! That is the only workable default: assuming an unannotated callee raises
//! anything would make every set `BaseException`.
//!
//! A clause may name a type parameter — `def f[T: OSError](e: T) raises T` — and
//! then what escapes a particular call is the set with what that call solved the
//! parameter to. So the parameter has to be declared an exception, since it
//! stands for one type the caller chooses.
//!
//! `try` narrows the set: exceptions raised in the `try` body that an `except`
//! clause catches do not escape, while the handler, `else` and `finally` bodies
//! contribute their own raises. `except*` is treated as catching nothing, since
//! what escapes it is a regrouped `ExceptionGroup`. A `with` statement raises what
//! its context managers' enter and exit methods raise, and stops what their exit
//! methods always swallow, as a guard on the exception in flight says. A generator
//! says what it does with an exception thrown in at its `yield` with a `Yield`
//! member of its set (see `ThrownFates`), which `contextmanager` turns into the
//! guard of the manager it builds.
//!
//! Known gaps, deliberate for now: constructor calls, operators and other
//! implicit dunder dispatch, and a `finally` block that swallows an in-flight
//! exception by returning, which only ever over-reports what escapes.
//!
//! See `docs/basedpython/features/exceptions.md`.

use std::cell::{OnceCell, RefCell};

use ruff_db::diagnostic::Annotation;
use ruff_db::parsed::parsed_module;
use ruff_python_ast::helpers::{TypeModifier, is_dunder};
use ruff_python_ast::name::Name;
use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{self as ast, Expr, PySourceType, Stmt};
use ruff_text_size::{Ranged, TextRange};
use ty_python_core::definition::Definition;
use ty_python_core::scope::{NodeWithScopeKind, ScopeId};
use ty_python_core::{EvaluationMode, ProgramFile, Truthiness, semantic_index};

use crate::Db;
use crate::place::builtins_symbol;
use crate::reified::{method_receiver, reified_class_reads, reified_type_param_names};
use crate::types::ProgramEnvironment;
use crate::types::call::{CalleeSolutions, DistributedSolution};
use crate::types::context::InferContext;
use crate::types::context_manager::ExceptionSuppression;
use crate::types::diagnostic::{
    INVALID_RAISES_CLAUSE, OVERRIDE_RAISE, UNDECLARED_RAISE, UNHANDLED_EXCEPTION,
};
use crate::types::function::{FunctionLiteral, FunctionType, OverloadLiteral};
use crate::types::generics::{
    AliasPolicy, ApplySpecialization, Specialization, enclosing_binding_contexts,
};
use crate::types::runtime_spelling::RuntimeSpelling;
use crate::types::signatures::{NarrowingGuardKind, Signature, SignatureRaises};
use crate::types::typevar::{BindingContext, BoundTypeVarInstance, TypeVarBoundOrConstraints};
use crate::types::visitor::any_over_type;
use crate::types::{
    CallArguments, ClassType, IntersectionBuilder, IntersectionType, KnownClass,
    MemberLookupPolicy, RestrictedType, Type, TypeContext, TypeMapping, UnionType,
    definition_expression_type, infer_definition_types, infer_scope_types,
};

/// One `raise` in a function body whose exception is not handled there.
#[derive(Debug, Clone, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) struct RaiseEffect<'db> {
    /// the exception instance type that escapes
    raised: Type<'db>,
    /// the `raise` or `assert` statement it escapes from
    range: TextRange,
}

/// What a call solved its callee's own type parameters to, recorded by inference.
///
/// A callee's exception set is written in terms of its type parameters, so what escapes a
/// particular call depends on what that call solved them to. Only the call itself knows — a
/// solution can come from the expected type as much as from the arguments — so inference records
/// it where it binds the call, rather than the exception analysis binding the call a second time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) enum CallSolution<'db> {
    /// The call bound, solving the callee's type parameters to this.
    Solved(Specialization<'db>),
    /// basedpython: the call bound once for each alternative of its union arguments, solving
    /// the callee's type parameters each time.
    Distributed(DistributedSolution<'db>),
    /// basedpython: the call bound, and its callee is not one function by name: a union, or an
    /// instance whose `__call__` runs. This is what it solved each to.
    PerCallee(CalleeSolutions<'db>),
    /// The call did not bind, so nothing is known about what it solved.
    Unbound,
}

impl<'db> CallSolution<'db> {
    /// `ty`, written in terms of the callee's type parameters, as the call sees it.
    pub(crate) fn substitute(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        ty: Type<'db>,
    ) -> Type<'db> {
        match self {
            Self::Solved(solution) => substitute_solution(db, env, ty, solution),
            Self::Distributed(solution) => UnionType::from_elements(
                db,
                env,
                solution.rows(db).iter().map(|row| {
                    row.specialization
                        .map_or(ty, |solution| substitute_solution(db, env, ty, solution))
                }),
            ),
            // which of them `ty` is written in terms of is for [`Self::of_function`] to say
            Self::PerCallee(_) | Self::Unbound => ty,
        }
    }

    /// What the call solved the type parameters of `function` to, one of those it may run.
    fn of_function(self, db: &'db dyn Db, function: FunctionType<'db>) -> Option<Self> {
        let Self::PerCallee(solutions) = self else {
            return Some(self);
        };
        let (_, specialization) = solutions
            .callees(db)
            .iter()
            .find(|(callee, _)| callee.function == Some(function))?;
        specialization.map(Self::Solved)
    }
}

/// One call in a function body whose exceptions are not fully handled there.
#[derive(Debug, Clone, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) struct CallEffect<'db> {
    callee: Callee<'db>,
    /// what the call itself solved the callee's own type parameters to
    solution: Option<CallSolution<'db>>,
    /// the `except` clauses and context managers around the call
    caught: Box<[CatchLevel<'db>]>,
    /// the call expression
    range: TextRange,
}

/// What a call calls, read for what it raises.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
enum Callee<'db> {
    /// a function as the call sees it: its type carries whatever specializations
    /// it went through on the way, as `f[OSError]`, `Reader[KeyError].read` and a
    /// bound method all do
    Function(FunctionType<'db>),
    /// any other callable, by what its signature says it raises: a parameter typed
    /// `() -> None raises KeyError`, or a lambda
    Signature(SignatureRaises<'db>),
}

/// One `except` clause, or a context manager, met by an exception on its way out
/// of the statement that holds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
enum Catch<'db> {
    /// stops what it certainly catches
    Stops(Type<'db>),
    /// re-raises what it may catch, which so goes on to the statement around this
    /// one rather than to a later clause of the same `try`
    Reraises(Type<'db>),
}

/// The clauses of one `try` statement, or the context managers of one `with`
/// statement, in the order an exception meets them.
type CatchLevel<'db> = Box<[Catch<'db>]>;

/// What a function body does that can raise, with its callees left unresolved.
///
/// Splitting the analysis here is what keeps the recursion cheap and safe:
/// collecting the effects reads the function's own inferred expression types,
/// while [`resolve_effects`] walks the call graph over effects alone and never
/// re-enters type inference.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) struct ExceptionEffects<'db> {
    /// exceptions raised directly and not caught in this body
    direct: Box<[RaiseEffect<'db>]>,
    /// calls whose exceptions are not fully caught in this body
    calls: Box<[CallEffect<'db>]>,
    /// what a generator body does with an exception thrown in at its `yield`s.
    /// `None` for a body with no `yield`
    thrown: Option<ThrownEffect<'db>>,
}

impl ExceptionEffects<'_> {
    /// Whether this body can raise nothing at all, without resolving any callee.
    pub(crate) fn is_empty(&self) -> bool {
        self.direct.is_empty() && self.calls.is_empty() && self.thrown.is_none()
    }
}

/// What a generator body does with an exception thrown in at its `yield`s.
#[derive(Debug, Clone, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
struct ThrownEffect<'db> {
    /// the fates over every `yield`
    fates: ThrownFates<'db>,
    /// the fates at each `yield`, which is where a mismatch with the declared
    /// fates is reported
    yields: Box<[YieldFates<'db>]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
struct YieldFates<'db> {
    fates: ThrownFates<'db>,
    range: TextRange,
}

/// What happens to an exception thrown in at a `yield` — the
/// `Yield[Suppresses=..., MaySuppress=...]` member of an exception set.
///
/// A generator can be handed an exception where it is suspended, which is what
/// `contextlib.contextmanager` does with whatever the body of a `with` statement
/// raises. Each exception thrown in either escapes the generator as itself or is
/// swallowed, and over every way the generator can run, an exception is in one of
/// three positions:
///
/// - it never escapes: in [`Self::suppresses`]
/// - it may escape, or may be swallowed: in [`Self::may_suppress`] alone
/// - it always escapes: in neither
///
/// `may_suppress` always includes `suppresses`, which is what lets `Yield`'s own
/// variance order two of them: what is suppressed is a promise, so suppressing
/// more keeps it, and what may be swallowed is a limit, so swallowing less stays
/// within it. An exception that never escapes counts as one that may be swallowed
/// even when the generator raises something else in its place, since the handler
/// that stops it is still a place the generator can carry on from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) struct ThrownFates<'db> {
    suppresses: Type<'db>,
    may_suppress: Type<'db>,
}

impl<'db> ThrownFates<'db> {
    /// Everything thrown in escapes: a bare `yield`.
    fn pass_through() -> Self {
        Self {
            suppresses: Type::Never,
            may_suppress: Type::Never,
        }
    }

    /// Nothing thrown in escapes.
    fn suppress_everything(db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Self {
        let everything = KnownClass::BaseException.to_instance(db, env);
        Self {
            suppresses: everything,
            may_suppress: everything,
        }
    }

    /// Anything thrown in may escape or be swallowed, which is all that can be
    /// said of a context manager whose exit method may suppress, but does not
    /// say what.
    fn unknown(db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Self {
        Self {
            suppresses: Type::Never,
            may_suppress: KnownClass::BaseException.to_instance(db, env),
        }
    }

    /// The fates where `suppresses` never escapes and `may_suppress`, with
    /// `suppresses` itself, may be swallowed.
    fn new(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        suppresses: Type<'db>,
        may_suppress: Type<'db>,
    ) -> Self {
        Self {
            suppresses,
            may_suppress: UnionType::from_two_elements(db, env, suppresses, may_suppress),
        }
    }

    /// The fates across two places an exception can be thrown in: one never
    /// escapes only if it never escapes at either.
    fn join(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>, other: Self) -> Self {
        Self::new(
            db,
            env,
            IntersectionType::from_elements(db, env, [self.suppresses, other.suppresses]),
            UnionType::from_two_elements(db, env, self.may_suppress, other.may_suppress),
        )
    }

    /// Whether a body with these fates stays within the ones `declared`: it lets
    /// escape no more than the declaration does, and swallows no more.
    fn fits(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>, declared: Self) -> bool {
        self.to_type(db, env)
            .is_assignable_to(db, env, declared.to_type(db, env))
    }

    /// The fates as the context manager or generator reading them can rely on:
    /// what is not known to be suppressed is not, and what is not known to pass
    /// through may be swallowed.
    fn materialized(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Self {
        Self::from_type(db, env, self.to_type(db, env).top_materialization(db, env))
            .unwrap_or_else(|| Self::unknown(db, env))
    }

    /// The `Yield[...]` instance these fates are written as in an exception set.
    fn to_type(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Type<'db> {
        KnownClass::Yield.to_specialized_instance(db, env, &[self.suppresses, self.may_suppress])
    }

    /// The fates `ty` writes, when it is a `Yield[...]` instance.
    fn from_type(db: &'db dyn Db, env: &ProgramEnvironment<'db>, ty: Type<'db>) -> Option<Self> {
        let specialization = ty.known_specialization(db, env, KnownClass::Yield)?;
        let [suppresses, may_suppress] = specialization.types(db) else {
            return None;
        };
        Some(Self::new(db, env, *suppresses, *may_suppress))
    }
}

/// `set` split into the exceptions that can escape on their own and the fates of
/// what is thrown in, when it says anything about that.
///
/// A dynamic member says nothing known about either, so it stays among the
/// exceptions, where it is never reported, and makes the fates gradual too.
fn split_fates<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    set: Type<'db>,
) -> (Type<'db>, Option<ThrownFates<'db>>) {
    let mut exceptions = Vec::new();
    let mut fates: Option<ThrownFates<'db>> = None;
    for element in union_elements(db, set) {
        let element_fates = match ThrownFates::from_type(db, env, element) {
            Some(element_fates) => element_fates,
            None if element.is_dynamic() => {
                exceptions.push(element);
                ThrownFates {
                    suppresses: element,
                    may_suppress: element,
                }
            }
            None => {
                exceptions.push(element);
                continue;
            }
        };
        fates = Some(match fates {
            Some(fates) => fates.join(db, env, element_fates),
            None => element_fates,
        });
    }
    (UnionType::from_elements(db, env, exceptions), fates)
}

/// `set` as a `raises` clause would write it: without a `Yield` member that passes
/// everything through, since a clause without one says the same, and naming the
/// class of an exception known to be exactly that class, as `raise ValueError`
/// raises.
pub(crate) fn as_written<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    set: Type<'db>,
) -> Type<'db> {
    let pass_through = ThrownFates::pass_through().to_type(db, env);
    UnionType::from_elements(
        db,
        env,
        union_elements(db, set)
            .into_iter()
            .filter(|element| *element != pass_through)
            .map(|element| element.erase_restriction(db)),
    )
}

/// `set` with each exception known to be exactly its class widened to that class.
pub(crate) fn without_exactness<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    set: Type<'db>,
) -> Type<'db> {
    UnionType::from_elements(
        db,
        env,
        union_elements(db, set)
            .into_iter()
            .map(|element| element.erase_restriction(db)),
    )
}

/// Whether `set` writes a `Yield` member.
fn has_yield_member<'db>(db: &'db dyn Db, env: &ProgramEnvironment<'db>, set: Type<'db>) -> bool {
    union_elements(db, set)
        .into_iter()
        .any(|element| ThrownFates::from_type(db, env, element).is_some())
}

/// Whether every exception `raised` can raise is one `allowed` allows, and what it
/// does with an exception thrown in stays within what `allowed` says.
///
/// A set with no `Yield` member lets everything thrown in pass through.
pub(crate) fn set_is_within<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    raised: Type<'db>,
    allowed: Type<'db>,
) -> bool {
    let (raised, raised_fates) = split_fates(db, env, raised);
    let (allowed, allowed_fates) = split_fates(db, env, allowed);
    escaping(db, env, raised, &[allowed]).is_none()
        && raised_fates.unwrap_or_else(ThrownFates::pass_through).fits(
            db,
            env,
            allowed_fates.unwrap_or_else(ThrownFates::pass_through),
        )
}

/// `set` without the fates of what is thrown in.
///
/// An ordinary call throws nothing in, so a generator's fates never reach its
/// caller: they are only read where something is thrown in, by `contextmanager`
/// through the guard of the manager it builds.
fn without_fates<'db>(db: &'db dyn Db, env: &ProgramEnvironment<'db>, set: Type<'db>) -> Type<'db> {
    split_fates(db, env, set).0
}

/// What `manager` does with an exception raised in the body of a `with`
/// statement it manages.
///
/// That is what its exit method's guard on the exception says, when it has one
/// (see [`exit_guard_fates`]). Otherwise the exit method's return type decides (see
/// [`Type::exception_suppression`]). Each member of a union of managers is read on
/// its own.
fn manager_fates<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    manager: Type<'db>,
    mode: EvaluationMode,
) -> ThrownFates<'db> {
    if let Some(union) = manager.as_union_like(db) {
        return union
            .elements(db)
            .iter()
            .map(|&element| manager_fates(db, env, element, mode))
            .reduce(|fates, element| fates.join(db, env, element))
            .unwrap_or_else(ThrownFates::pass_through);
    }

    // nothing is known of what a manager nothing is known about swallows
    if manager.is_dynamic() {
        return ThrownFates::unknown(db, env);
    }

    let exit = if mode.is_async() {
        "__aexit__"
    } else {
        "__exit__"
    };
    if let Some(exit) = manager_method(db, env, manager, exit)
        && let [signature] = exit.signature(db).overloads.as_slice()
        && let Some(fates) = exit_guard_fates(db, env, signature, 1)
    {
        // a guard written in terms of a type nothing is known about, as a context
        // manager built from a generator nothing is known about has, is read at its
        // safe end
        return fates.materialized(db, env);
    }

    match manager.exception_suppression(db, env, mode) {
        ExceptionSuppression::Always => ThrownFates::suppress_everything(db, env),
        ExceptionSuppression::Possible | ExceptionSuppression::Unknown => {
            ThrownFates::unknown(db, env)
        }
        ExceptionSuppression::Never => ThrownFates::pass_through(),
    }
}

/// What `exit`, a context manager's exit method, swallows by its guard on the
/// exception it is handed.
///
/// An exit method swallows the exception in flight exactly when it returns
/// something true, so a guard on that exception is the whole of what it does with
/// it: where the call is true is what may be swallowed, and where it is false is
/// what escapes. `-> value is KeyError` swallows a `KeyError` and nothing else,
/// and so does `-> type is type[KeyError]`, a guard on the exception's class. A
/// `TypeGuard`, true on one side only, may swallow what it names. `None` when the
/// exit method has no guard on the exception.
///
/// `signature` is the exit method's, with `receivers` positional parameters ahead
/// of the exception's class: one for the method itself, none once it is bound.
fn exit_guard_fates<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    signature: &Signature<'db>,
    receivers: usize,
) -> Option<ThrownFates<'db>> {
    // `__exit__(self, type, value, traceback)`: after the receiver come the
    // exception's class and then the exception itself
    let mut parameters = signature.parameters().positional().skip(receivers);
    let class = parameters.next()?.name()?;
    let value = parameters.next()?.name()?;
    let (guard, of_class) = signature.narrowing_guards.iter().find_map(|guard| {
        if !guard.members.is_empty() {
            None
        } else if guard.name == *value {
            Some((guard, false))
        } else if guard.name == *class {
            Some((guard, true))
        } else {
            None
        }
    })?;
    // what the true side narrows to may be swallowed, and what the false side rules
    // out never escapes
    let (swallowed, ruled_out) = match guard.kind {
        NarrowingGuardKind::Predicate => match signature.return_ty {
            Type::TypeIs(type_is) => {
                let narrowed = type_is.type_argument(db);
                (Some(narrowed), Some(narrowed))
            }
            Type::TypeGuard(type_guard) => (Some(type_guard.return_type(db)), None),
            _ => return None,
        },
        NarrowingGuardKind::PredicateElse { narrowed, excluded } => (Some(narrowed), excluded),
        NarrowingGuardKind::InferredPredicate { positive, negative } => {
            (positive, negative.map(|negative| negative.negate(db, env)))
        }
        NarrowingGuardKind::Asserts { .. }
        | NarrowingGuardKind::AssertsType { .. }
        | NarrowingGuardKind::InferredAssertion { .. } => return None,
    };

    let everything = KnownClass::BaseException.to_instance(db, env);
    // the exceptions among `ty`, read as instances when the guard is on the class
    let exceptions_in = |ty: Type<'db>| {
        let instances = if of_class {
            ty.to_instance_approximation(db, env)?
        } else {
            ty
        };
        Some(
            IntersectionBuilder::new(db, env)
                .add_positive(everything)
                .add_positive(instances)
                .build(),
        )
    };
    let suppresses = ruled_out.and_then(exceptions_in).unwrap_or(Type::Never);
    let may_suppress = swallowed.and_then(exceptions_in).unwrap_or(everything);
    Some(ThrownFates::new(db, env, suppresses, may_suppress))
}

/// Whether a bound exit method with `signature` may swallow anything at all by its
/// guard on the exception it is handed, or `None` when it has no such guard.
///
/// This is the typing specification's question, which assumes the best of what is
/// not known: a guard in terms of a type nothing is known about is read as
/// swallowing nothing, as a context manager built from a python generator is
/// taken to by the specification.
pub(crate) fn exit_guard_may_swallow<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    signature: &Signature<'db>,
) -> Option<bool> {
    let fates = exit_guard_fates(db, env, signature, 0)?;
    Some(
        !fates
            .may_suppress
            .bottom_materialization(db, env)
            .is_never(),
    )
}

/// The exceptions `manager` may swallow when its `with` body raises.
pub(crate) fn manager_may_swallow<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    manager: Type<'db>,
    mode: EvaluationMode,
) -> Type<'db> {
    manager_fates(db, env, manager, mode).may_suppress
}

/// What looking up a name that may be unbound raises: exactly `NameError`, or
/// exactly `UnboundLocalError` for a local.
pub(crate) fn name_lookup_exceptions<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
) -> Type<'db> {
    UnionType::from_elements(
        db,
        env,
        ["NameError", "UnboundLocalError"].map(|name| {
            builtins_symbol(db, env, name)
                .place
                .ignore_possibly_undefined()
                .and_then(|class| exact_instance(db, env, class))
                .unwrap_or_else(|| KnownClass::BaseException.to_instance(db, env))
        }),
    )
}

/// The exception `raise` raises when handed a value of type `raised`.
///
/// Raising a class calls it with no arguments, so `raise ValueError` raises a
/// `ValueError` and nothing else, which is what lets a context manager that
/// swallows `TypeError` be known not to swallow it. That holds only when the call
/// itself cannot raise: it has to bind, and its constructor has to be one whose
/// body is not visible, which raises nothing as far as this analysis is
/// concerned. Otherwise the constructor may raise anything in its place. A value
/// raised as it is keeps its type, and anything not an exception is approximated
/// by `BaseException`.
pub(crate) fn raised_exception<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    raised: Type<'db>,
) -> Type<'db> {
    let anything = || KnownClass::BaseException.to_instance(db, env);
    if raised.is_class_literal() {
        return if constructs_without_raising(db, env, raised)
            && let Some(exact) = exact_instance(db, env, raised)
        {
            exact
        } else {
            anything()
        };
    }
    if raised.is_assignable_to(db, env, KnownClass::BaseException.to_subclass_of(db, env)) {
        raised
            .to_instance_approximation(db, env)
            .unwrap_or_else(anything)
    } else if raised.is_assignable_to(db, env, KnownClass::BaseException.to_instance(db, env)) {
        raised
    } else {
        anything()
    }
}

/// Whether calling `class` with no arguments binds, and reaches only code that raises
/// nothing: a metaclass `__call__`, if the metaclass has one of its own, and the class's
/// `__new__` and `__init__`.
///
/// A metaclass `__call__` comes first, and decides whether the constructors run at all, so
/// `raise C` with one that raises raises that instead of a `C`.
fn constructs_without_raising<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: Type<'db>,
) -> bool {
    class.try_call(db, env, &CallArguments::none()).is_ok()
        && constructors_raise_nothing(db, env, class)
}

/// What making an instance of `class` and raising it raises, where that is exactly an instance of
/// `class`.
///
/// Whether the call binds is asked only of one without arguments, which is what `raise C` makes.
pub(crate) fn constructed_exception<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: Type<'db>,
    arguments: Option<&ast::Arguments>,
) -> Option<Type<'db>> {
    let has_arguments = arguments.is_some_and(|arguments| !arguments.is_empty());
    let constructs = metaclass_call(db, env, class).is_none()
        && (has_arguments || class.try_call(db, env, &CallArguments::none()).is_ok())
        && new_and_init_raise_nothing(db, env, class);
    // `OSError(2, "gone")` is a `FileNotFoundError`
    let picks_a_subclass = has_arguments
        && class
            .as_class_literal()
            .is_none_or(|class| class.name(db) == "OSError");
    (constructs
        && !picks_a_subclass
        && !(has_arguments && inspects_its_arguments(db, env, class))
        && constructor_is_builtin(db, env, class, "__new__"))
    .then(|| exact_instance(db, env, class))
    .flatten()
}

/// Whether `class` is one of the exceptions whose own constructor looks into what it is given,
/// and so raises something else for a value its signature allows: `ExceptionGroup("", [])` is a
/// `ValueError`.
fn inspects_its_arguments<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: Type<'db>,
) -> bool {
    [
        "BaseExceptionGroup",
        "SyntaxError",
        "UnicodeDecodeError",
        "UnicodeEncodeError",
        "UnicodeTranslateError",
    ]
    .into_iter()
    .any(|name| {
        builtins_symbol(db, env, name)
            .place
            .ignore_possibly_undefined()
            .and_then(|base| base.to_instance_approximation(db, env))
            .is_some_and(|base| {
                class
                    .to_instance_approximation(db, env)
                    .is_none_or(|instance| instance.is_subtype_of(db, env, base))
            })
    })
}

/// Whether making an instance of the exception `class` from `arguments` runs nothing written in
/// the source, and cannot fail.
///
/// That the arguments are ones the constructor takes is left to the checker, which cannot tell
/// what names a `**` holds.
pub(crate) fn constructs_certainly<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: Type<'db>,
    arguments: Option<&ast::Arguments>,
) -> bool {
    arguments.is_none_or(|arguments| {
        arguments
            .keywords
            .iter()
            .all(|keyword| keyword.arg.is_some())
            && (arguments.is_empty() || !inspects_its_arguments(db, env, class))
    }) && metaclass_call(db, env, class).is_none()
        && ["__new__", "__init__"]
            .into_iter()
            .all(|name| constructor_is_builtin(db, env, class, name))
}

/// Whether the constructor `name` that `class` has is one of a stub file, and so hands back an
/// instance of the class it is called on.
fn constructor_is_builtin<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: Type<'db>,
    name: &str,
) -> bool {
    class
        .member_lookup_with_policy(db, env, name, MemberLookupPolicy::default())
        .place
        .ignore_possibly_undefined()
        .and_then(|constructor| match constructor {
            Type::FunctionLiteral(function) => Some(function),
            Type::BoundMethod(method) => method.function(db),
            _ => None,
        })
        .is_some_and(|constructor| constructor.file(db).is_stub(db))
}

/// The `__call__` of the metaclass of `class`, where it is not that of `type`.
fn metaclass_call<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: Type<'db>,
) -> Option<Type<'db>> {
    class
        .member_lookup_with_policy(
            db,
            env,
            "__call__",
            MemberLookupPolicy::NO_INSTANCE_FALLBACK
                | MemberLookupPolicy::META_CLASS_NO_TYPE_FALLBACK,
        )
        .place
        .ignore_possibly_undefined()
}

/// Whether what runs when `class` is called raises nothing, whatever it is called with.
fn constructors_raise_nothing<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: Type<'db>,
) -> bool {
    // `type.__call__` is left out of this lookup: it only runs `__new__` and `__init__`
    metaclass_call(db, env, class).is_none_or(|call| raises_nothing(db, env, call))
        && new_and_init_raise_nothing(db, env, class)
}

fn new_and_init_raise_nothing<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: Type<'db>,
) -> bool {
    ["__new__", "__init__"].into_iter().all(|name| {
        class
            .member_lookup_with_policy(db, env, name, MemberLookupPolicy::default())
            .place
            .ignore_possibly_undefined()
            .is_some_and(|constructor| raises_nothing(db, env, constructor))
    })
}

/// Whether a call to `callable`, a function or a method bound to its receiver, raises nothing.
fn raises_nothing<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    callable: Type<'db>,
) -> bool {
    let function = match callable {
        Type::FunctionLiteral(function) => function,
        Type::BoundMethod(method) => match method.function(db) {
            Some(function) => function,
            None => return false,
        },
        _ => return false,
    };
    without_fates(db, env, function_type_raised_exceptions(db, env, function)).is_never()
}

/// The exact instance of a class literal of an exception class.
fn exact_instance<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: Type<'db>,
) -> Option<Type<'db>> {
    if !class.is_class_literal()
        || !class.is_assignable_to(db, env, KnownClass::BaseException.to_subclass_of(db, env))
    {
        return None;
    }
    let instance = class.to_instance_approximation(db, env)?;
    Some(RestrictedType::from_type_expression(
        db,
        env,
        TypeModifier::Final,
        instance,
    ))
}

/// `manager`'s method `name`, bound to it, when it is a function.
fn manager_method<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    manager: Type<'db>,
    name: &str,
) -> Option<FunctionType<'db>> {
    match manager
        .member_lookup_with_policy(db, env, name, MemberLookupPolicy::NO_INSTANCE_FALLBACK)
        .place
        .ignore_possibly_undefined()?
    {
        Type::BoundMethod(method) => method.function(db),
        Type::FunctionLiteral(function) => Some(function),
        _ => None,
    }
}

/// Whether the exceptions raised in `file` are tracked: always in basedpython, and in
/// python when `python-exception-tracking` asks for it.
pub(crate) fn tracks_exceptions(db: &dyn Db, file: ruff_db::files::File) -> bool {
    file.source_type(db).is_basedpython() || db.python_exception_tracking(file)
}

/// The exceptions a call to `overload` can raise: its declared `raises` clause
/// when it has one, and otherwise the set inferred from its body.
fn raised_exceptions<'db>(db: &'db dyn Db, overload: OverloadLiteral<'db>) -> Type<'db> {
    declared_exceptions(db, overload).unwrap_or_else(|| inferred_exceptions(db, overload))
}

/// The exceptions a call to `function` can raise.
///
/// An overloaded function contributes the union of what its overloads and its
/// implementation may raise. Which overload a given call matched is not known
/// here, so this is an upper bound — deliberately, since the safe direction for
/// an escape check is to name an exception that cannot happen rather than to
/// miss one that can.
pub(crate) fn function_raised_exceptions<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    function: FunctionLiteral<'db>,
) -> Type<'db> {
    UnionType::from_elements(
        db,
        env,
        function
            .iter_overloads_and_implementation(db)
            .map(|overload| raised_exceptions(db, overload))
            .collect::<Vec<_>>(),
    )
}

/// The exceptions a call through `function` can raise: the set of the function it
/// is a type of, specialized the way that type has been.
fn function_type_raised_exceptions<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    function: FunctionType<'db>,
) -> Type<'db> {
    function.applied_specializations(db).iter().fold(
        function_raised_exceptions(db, env, function.literal(db)),
        |raised, specialization| substitute_solution(db, env, raised, *specialization),
    )
}

/// `ty` with each type parameter `solution` solves replaced by what it solved it to.
///
/// The parameters are matched as parameters, not as occurrences: a call binds a fresh
/// occurrence of its callee's type parameters, so a solution is keyed on that, while the
/// callee's set is written in the source-level one. `f(KeyError())` inside
/// `def f[T](e: T)` solves the fresh `T` to `KeyError`, and that is the `T` of `f`'s clause.
fn substitute_solution<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
    solution: Specialization<'db>,
) -> Type<'db> {
    let solved: Vec<(BoundTypeVarInstance<'db>, Type<'db>)> = solution
        .generic_context(db)
        .variables(db)
        .zip(solution.types(db).iter().copied())
        .collect();
    let solved_for = |bound_typevar: BoundTypeVarInstance<'db>| {
        solved
            .iter()
            .find(|(variable, _)| variable.is_occurrence_of_same_parameter(db, bound_typevar))
            .map(|(_, ty)| *ty)
    };
    widen_type_parameters(
        db,
        env,
        ty,
        |bound_typevar| solved_for(bound_typevar).is_some(),
        |bound_typevar| solved_for(bound_typevar).unwrap_or(Type::TypeVar(bound_typevar)),
    )
}

/// Whether applying `specialization` to `function` can change what a call to it raises — which
/// is when its [`FunctionType`] has to remember the specialization.
///
/// Only a function with an exception set of its own has one to change: a `.by` function, whose
/// body may raise, or a stub that declares a `raises` clause. And a specialization only reaches
/// that set when it substitutes type parameters the function can name — its own, or those of the
/// class or function it is defined in. Anything else, such as the solution of a generic call the
/// function is merely passed to, substitutes nothing the set can mention.
pub(crate) fn specialization_reaches_exception_set<'db>(
    db: &'db dyn Db,
    function: FunctionLiteral<'db>,
    specialization: Specialization<'db>,
) -> bool {
    let overload = function.last_definition;
    let has_exception_set = match overload.file(db).source_type(db) {
        PySourceType::BasedPython => true,
        PySourceType::BasedPythonStub => function
            .iter_overloads_and_implementation(db)
            .any(|overload| declares_raises(db, overload)),
        PySourceType::Python | PySourceType::Stub | PySourceType::Ipynb => false,
    };
    has_exception_set && substitutes_a_visible_parameter(db, overload, specialization)
}

/// [`specialization_reaches_exception_set`] for one overload, as a signature carrying that
/// overload's set is specialized.
pub(crate) fn specialization_reaches_overload<'db>(
    db: &'db dyn Db,
    overload: OverloadLiteral<'db>,
    specialization: Specialization<'db>,
) -> bool {
    let has_exception_set = match overload.file(db).source_type(db) {
        PySourceType::BasedPython => true,
        PySourceType::BasedPythonStub => declares_raises(db, overload),
        PySourceType::Python | PySourceType::Stub | PySourceType::Ipynb => false,
    };
    has_exception_set && substitutes_a_visible_parameter(db, overload, specialization)
}

/// Whether `specialization` substitutes a type parameter that `overload`'s body can see, and so
/// that its exception set can name.
fn substitutes_a_visible_parameter<'db>(
    db: &'db dyn Db,
    overload: OverloadLiteral<'db>,
    specialization: Specialization<'db>,
) -> bool {
    let Some(substituted) = specialization
        .generic_context(db)
        .variables(db)
        .next()
        .map(|variable| variable.binding_context(db))
    else {
        return false;
    };
    enclosing_binding_contexts(
        db,
        semantic_index(db, overload.program_file(db)),
        overload.body_scope(db).file_scope_id(db),
    )
    .any(|visible| visible == substituted)
}

/// Whether `overload` writes a `raises` clause, read off the syntax alone.
#[salsa::tracked(returns(copy), heap_size = ruff_memory_usage::heap_size)]
fn declares_raises<'db>(db: &'db dyn Db, overload: OverloadLiteral<'db>) -> bool {
    let module = parsed_module(db, overload.python_file(db)).load(db);
    overload
        .node(db, overload.file(db), &module)
        .raises
        .is_some()
}

/// The type named by `overload`'s `raises` clause, or `None` when it has none.
///
/// `raises ...` is the gradual set: it declares that the function may raise
/// anything, which is what a dynamic type already means here.
#[salsa::tracked(
    returns(copy),
    cycle_initial = |_, _, _, _| None,
    heap_size = ruff_memory_usage::heap_size,
)]
pub(crate) fn declared_exceptions<'db>(
    db: &'db dyn Db,
    overload: OverloadLiteral<'db>,
) -> Option<Type<'db>> {
    let file = overload.file(db);
    if !file.source_type(db).is_basedpython() {
        return None;
    }
    let module = parsed_module(db, overload.python_file(db)).load(db);
    let raises = overload.node(db, file, &module).raises.as_deref()?;

    if raises.is_ellipsis_literal_expr() {
        return Some(Type::unknown());
    }

    let declared = definition_expression_type(db, overload.definition(db), raises);
    // a generator whose clause has no `Yield` member lets everything thrown in pass
    // through, which its set then says outright, so that it compares with another
    // set's `Yield` member as what it is
    let env = &ProgramEnvironment::from_file(overload.program_file(db));
    let is_generator = overload
        .body_scope(db)
        .file_scope_id(db)
        .is_generator_function(semantic_index(db, overload.program_file(db)));
    if is_generator && split_fates(db, env, declared).1.is_none() {
        return Some(UnionType::from_two_elements(
            db,
            env,
            declared,
            ThrownFates::pass_through().to_type(db, env),
        ));
    }
    Some(declared)
}

/// The exceptions `overload`'s body can raise, ignoring any declared clause.
#[salsa::tracked(
    returns(copy),
    cycle_initial = |_, _, _, _| Type::Never,
    cycle_fn = |db, cycle: &salsa::Cycle, _previous: &Type<'db>, current: Type<'db>, overload: OverloadLiteral<'db>| {
        if cycle.iteration() <= crate::TAINTED_CYCLES {
            current
        } else {
            // a recursive call that solves a type parameter to something built from it
            // (`f(Wrapped(e))` inside `def f[T](e: T)`) adds to the set on every round.
            // with every type parameter at its ceiling nothing is left to substitute, so
            // the next round reproduces this one
            let env = &ProgramEnvironment::from_file(overload.program_file(db));
            widen_to_ceilings(db, env, current)
        }
    },
    heap_size = ruff_memory_usage::heap_size,
)]
pub(crate) fn inferred_exceptions<'db>(
    db: &'db dyn Db,
    overload: OverloadLiteral<'db>,
) -> Type<'db> {
    let env = &ProgramEnvironment::from_file(overload.program_file(db));
    let body_scope = overload.body_scope(db);
    let visible = visible_binding_contexts(db, overload.program_file(db), body_scope);
    let effects = body_exception_effects(db, overload);
    let raised = resolve_effects(
        db,
        env,
        effects,
        &CallSite {
            body_scope,
            visible: &visible,
            resolves_recursion: true,
        },
    );
    match &effects.thrown {
        Some(thrown) => {
            UnionType::from_two_elements(db, env, raised, thrown.fates.to_type(db, env))
        }
        None => raised,
    }
}

/// each place in `overload`'s body that something escapes from — a `raise`, an `assert`, or a
/// call whose exceptions are not all caught around it — paired with what escapes there: the parts
/// [`inferred_exceptions`] is the union of, found the same way
pub(crate) fn inferred_exception_sites<'db>(
    db: &'db dyn Db,
    overload: OverloadLiteral<'db>,
) -> Vec<(TextRange, Type<'db>)> {
    let env = &ProgramEnvironment::from_file(overload.program_file(db));
    let body_scope = overload.body_scope(db);
    let visible = visible_binding_contexts(db, overload.program_file(db), body_scope);
    escaping_sites(
        db,
        env,
        body_exception_effects(db, overload),
        &CallSite {
            body_scope,
            visible: &visible,
            resolves_recursion: true,
        },
        &[],
    )
}

/// [`ExceptionEffects`] for `overload`'s body, read off its own inferred types.
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _| ExceptionEffects::default(),
    heap_size = ruff_memory_usage::heap_size,
)]
pub(crate) fn body_exception_effects<'db>(
    db: &'db dyn Db,
    overload: OverloadLiteral<'db>,
) -> ExceptionEffects<'db> {
    let env = &ProgramEnvironment::from_file(overload.program_file(db));
    let file = overload.file(db);
    if !tracks_exceptions(db, file) {
        return ExceptionEffects::default();
    }
    let module = parsed_module(db, overload.python_file(db)).load(db);
    let node = overload.node(db, file, &module);
    let inference = infer_scope_types(db, overload.body_scope(db), TypeContext::default());

    collect_exception_effects(
        db,
        env,
        |collector| collector.visit_body(&node.body),
        |expr| inference.expression_type(expr),
        |call| inference.call_solution(call),
    )
}

/// Where a body's calls are made from, which decides what the type parameters in
/// their callees' sets can name.
struct CallSite<'a, 'db> {
    /// the body the calls are written in
    body_scope: ScopeId<'db>,
    /// the binding contexts whose type parameters are in scope in that body
    visible: &'a [BindingContext<'db>],
    /// whether a call back into this body's own function may be resolved, which
    /// for a function without a declared clause means computing its set from
    /// inside the computation of that same set
    resolves_recursion: bool,
}

/// The binding contexts whose type parameters name something inside `body_scope`:
/// the function's own, and those of every class and function it is nested in.
fn visible_binding_contexts<'db>(
    db: &'db dyn Db,
    program_file: ProgramFile<'db>,
    body_scope: ScopeId<'db>,
) -> Vec<BindingContext<'db>> {
    enclosing_binding_contexts(
        db,
        semantic_index(db, program_file),
        body_scope.file_scope_id(db),
    )
    .collect()
}

/// Union the exceptions escaping `effects`, following each call into its callee.
fn resolve_effects<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    effects: &ExceptionEffects<'db>,
    site: &CallSite<'_, 'db>,
) -> Type<'db> {
    UnionType::from_elements(
        db,
        env,
        escaping_sites(db, env, effects, site, &[])
            .into_iter()
            .map(|(_, raised)| raised),
    )
}

/// Each place in a body that can raise something none of `allowed` covers,
/// paired with what escapes there.
///
/// One place can be several effects — a `with` item both enters and exits its
/// context manager — so what escapes at the same place is reported once.
fn escaping_sites<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    effects: &ExceptionEffects<'db>,
    site: &CallSite<'_, 'db>,
    allowed: &[Type<'db>],
) -> Vec<(TextRange, Type<'db>)> {
    let mut sites: Vec<(TextRange, Type<'db>)> = Vec::new();
    for (range, escaped) in escaping_effects(db, env, effects, site, allowed) {
        match sites.iter_mut().find(|(seen, _)| *seen == range) {
            Some((_, union)) => *union = UnionType::from_two_elements(db, env, *union, escaped),
            None => sites.push((range, escaped)),
        }
    }
    sites
}

/// What escapes each effect in a body that none of `allowed` covers.
fn escaping_effects<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    effects: &ExceptionEffects<'db>,
    site: &CallSite<'_, 'db>,
    allowed: &[Type<'db>],
) -> Vec<(TextRange, Type<'db>)> {
    let direct = effects
        .direct
        .iter()
        .filter_map(|raise| Some((raise.range, escaping(db, env, raise.raised, allowed)?)));

    let from_calls = effects
        .calls
        .iter()
        .filter(|call| !skips_recursive_call(db, call, site))
        .filter_map(|call| {
            let raised = escaping_catches(
                db,
                env,
                call_raised_exceptions(db, env, call, site),
                &call.caught,
            )?;
            Some((call.range, escaping(db, env, raised, allowed)?))
        });

    direct.chain(from_calls).collect()
}

/// Whether `call` is a call back into the function whose body `site` is, and is
/// left out of that body's set.
///
/// A function with a declared clause is resolved from the declaration, never
/// from its body, so a call back into it is resolved like any other call. Without
/// one, the call raises what the body is being computed to raise, which is where
/// two cases part:
///
/// - a call that changes nothing — no specialization on the way, and a solution
///   that substitutes nothing — contributes exactly the set being computed. It is
///   the identity of the union, and dropping it is exact
/// - a call that does change something (`f(KeyError())` inside `def f[T](e: T)`)
///   raises the set with that change, so it has to be resolved. That is a fixpoint
///   over [`inferred_exceptions`], which is only safe where that query is what is
///   running: the check on a body is inside the body's own inference, and
///   resolving there would re-enter it
fn skips_recursive_call<'db>(
    db: &'db dyn Db,
    call: &CallEffect<'db>,
    site: &CallSite<'_, 'db>,
) -> bool {
    let Callee::Function(function) = call.callee else {
        return false;
    };
    let callee = function.literal(db);
    if !callee
        .iter_overloads_and_implementation(db)
        .any(|overload| overload.body_scope(db) == site.body_scope)
    {
        return false;
    }
    if callee
        .iter_overloads_and_implementation(db)
        .any(|overload| declared_exceptions(db, overload).is_some())
    {
        return false;
    }
    let changes_nothing = function.applied_specializations(db).is_empty()
        && !matches!(
            call.solution,
            Some(
                CallSolution::Solved(_) | CallSolution::Distributed(_) | CallSolution::PerCallee(_)
            )
        );
    changes_nothing || !site.resolves_recursion
}

/// The exceptions escaping one call: the callee's set, specialized the way the
/// call sees the callee and by what the call solved.
///
/// A type parameter still left in it is one the call did not solve — an explicit
/// specialization does not survive into anything a call can read, and a call that
/// fails to bind solves nothing. Whether that matters depends on where the call is
/// written. A parameter bound by something enclosing the call names a real type
/// there: a caller's own `U` passed on to `f(u)`, a closure over its enclosing
/// function's `T`, a method's `self.m()` within its class. Anything else names
/// nothing at the call, so it stands for everything it was declared to allow —
/// and a `raises` clause may only name a parameter whose ceiling is exceptions.
/// For a call that did not bind, it stands for nothing known at all.
fn call_raised_exceptions<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    call: &CallEffect<'db>,
    site: &CallSite<'_, 'db>,
) -> Type<'db> {
    let raised = match call.callee {
        Callee::Function(function) => function_type_raised_exceptions(db, env, function),
        Callee::Signature(raises) => raises.resolve(db, env).unwrap_or_else(Type::unknown),
    };
    let raised = without_fates(db, env, raised);
    let raised = call
        .solution
        .map_or(raised, |solution| solution.substitute(db, env, raised));
    widen_type_parameters(
        db,
        env,
        raised,
        |bound_typevar| !site.visible.contains(&bound_typevar.binding_context(db)),
        |bound_typevar| match call.solution {
            Some(CallSolution::Unbound) => Type::unknown(),
            Some(
                CallSolution::Solved(_) | CallSolution::Distributed(_) | CallSolution::PerCallee(_),
            )
            | None => bound_typevar.typevar(db).declared_ceiling(db, env),
        },
    )
}

/// What a call to `callee`, which never returns, is certain to raise, where that is known.
///
/// The set of a function is what is known of it, not all it can do: a callee without a `raises`
/// clause whose body is not visible adds nothing to it, and a call may run forever rather than
/// raise anything. So a set inferred from a body is an answer only where that body
/// ends in one of its members, which `ends_in_its_set` answers
/// of an overload and whether its clause is written, and a callee that says nothing has none.
pub(crate) fn call_exceptions<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    callee: Type<'db>,
    solution: Option<CallSolution<'db>>,
    ends_in_its_set: impl Fn(OverloadLiteral<'db>, bool) -> bool,
) -> Option<Type<'db>> {
    if matches!(solution, Some(CallSolution::Unbound)) {
        return None;
    }
    let raised = match callee {
        Type::Callable(callable) => {
            let raised = callable
                .signatures(db)
                .overloads
                .iter()
                .map(|signature| signature.raises.resolve(db, env))
                .collect::<Option<Vec<_>>>()?;
            UnionType::from_elements(db, env, raised)
        }
        Type::FunctionLiteral(_) | Type::BoundMethod(_) => {
            let function = match callee {
                Type::BoundMethod(method) => method.function(db)?,
                Type::FunctionLiteral(function) => function,
                _ => return None,
            };
            let is_known = |overload: OverloadLiteral<'db>| {
                let is_declared = declared_exceptions(db, overload).is_some();
                let file = overload.file(db);
                if file.is_stub(db) {
                    is_declared
                } else {
                    (is_declared || tracks_exceptions(db, file))
                        && ends_in_its_set(overload, is_declared)
                }
            };
            let (overloads, implementation) = function.overloads_and_implementation(db);
            let all_known = match implementation {
                Some(implementation) => is_known(implementation),
                None => overloads
                    .iter()
                    .all(|overload| declared_exceptions(db, *overload).is_some()),
            };
            if !all_known {
                return None;
            }
            function_type_raised_exceptions(db, env, function)
        }
        _ => return None,
    };

    let raised = without_fates(db, env, raised);
    let raised = solution.map_or(raised, |solution| solution.substitute(db, env, raised));
    let raised = widen_type_parameters(
        db,
        env,
        raised,
        |_| true,
        |bound_typevar| bound_typevar.typevar(db).declared_ceiling(db, env),
    );
    let raised = as_written(db, env, raised);
    let is_named = !raised.is_never()
        && union_elements(db, raised)
            .iter()
            .all(|element| !element.is_dynamic());
    is_named.then_some(raised)
}

/// `ty` with every type parameter in it widened to its declared ceiling.
///
/// A ceiling is everything a parameter may be, which is the safe reading of what
/// may escape and what may be swallowed, but not of what is always suppressed: a
/// `Suppresses` naming a parameter promises only what the parameter turns out to
/// be. So that promise is dropped, and what it named counts as maybe instead.
fn widen_to_ceilings<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> Type<'db> {
    let widen = |ty| {
        widen_type_parameters(
            db,
            env,
            ty,
            |_| true,
            |bound_typevar| bound_typevar.typevar(db).declared_ceiling(db, env),
        )
    };
    let (exceptions, fates) = split_fates(db, env, ty);
    let Some(fates) = fates else {
        return widen(exceptions);
    };
    let names_a_parameter = any_over_type(db, env, fates.suppresses, false, |nested| {
        matches!(nested, Type::TypeVar(_))
    });
    let suppresses = if names_a_parameter {
        Type::Never
    } else {
        fates.suppresses
    };
    let fates = ThrownFates::new(db, env, suppresses, widen(fates.may_suppress));
    UnionType::from_two_elements(db, env, widen(exceptions), fates.to_type(db, env))
}

/// What a call to `overload` can raise, with every type parameter at its ceiling:
/// what a signature built from it says, once it no longer knows what the function
/// was specialized to.
///
/// `None` for a stub without a clause. Nothing it raises counts against a caller,
/// but nothing is known either about what it does with an exception thrown in,
/// so the set is not `Never`.
///
/// `None` too for a function that is not a generator function, but may hand one back. It is
/// where that generator comes from without being it: what the generator raises as it runs,
/// and what it does with an exception thrown in, are the generator's own, which this body does
/// not show. `contextmanager(factory)` with `def factory() -> Generator[None]: return inner()`
/// runs `inner`'s body, not `factory`'s.
pub(crate) fn overload_raised_ceiling<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    overload: OverloadLiteral<'db>,
    specializations: &[Specialization<'db>],
) -> Option<Type<'db>> {
    if hands_back_an_unseen_generator(db, env, overload) {
        return None;
    }
    let raised = match declared_exceptions(db, overload) {
        Some(declared) => declared,
        None if overload.file(db).is_stub(db) => return None,
        None => inferred_exceptions(db, overload),
    };
    let raised = specializations
        .iter()
        .fold(raised, |raised, specialization| {
            substitute_solution(db, env, raised, *specialization)
        });
    Some(widen_to_ceilings(db, env, raised))
}

/// Whether `overload` is not a generator function, yet may return a generator — see
/// [`may_be_a_generator`].
fn hands_back_an_unseen_generator<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    overload: OverloadLiteral<'db>,
) -> bool {
    let index = semantic_index(db, overload.program_file(db));
    !overload
        .body_scope(db)
        .file_scope_id(db)
        .is_generator_function(index)
        && may_be_a_generator(db, env, overload.signature(db).return_ty)
}

/// The exceptions a lambda can raise.
#[salsa::tracked(
    returns(copy),
    cycle_initial = |_, _, _, _| Type::Never,
    heap_size = ruff_memory_usage::heap_size,
)]
pub(crate) fn lambda_raised_exceptions<'db>(db: &'db dyn Db, scope: ScopeId<'db>) -> Type<'db> {
    let program_file = scope.program_file(db);
    let env = &ProgramEnvironment::from_file(program_file);
    let module = parsed_module(db, scope.python_file(db)).load(db);
    let NodeWithScopeKind::Lambda(lambda) = scope.node(db) else {
        return Type::Never;
    };
    let inference = infer_scope_types(db, scope, TypeContext::default());
    let effects = collect_exception_effects(
        db,
        env,
        |collector| collector.visit_expr(&lambda.node(&module).body),
        |expr| inference.expression_type(expr),
        |call| inference.call_solution(call),
    );
    let visible = visible_binding_contexts(db, program_file, scope);
    resolve_effects(
        db,
        env,
        &effects,
        &CallSite {
            body_scope: scope,
            visible: &visible,
            resolves_recursion: true,
        },
    )
}

/// `ty` with every type parameter `widen` accepts replaced by `replacement` of it.
fn widen_type_parameters<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
    widen: impl Fn(BoundTypeVarInstance<'db>) -> bool,
    replacement: impl Fn(BoundTypeVarInstance<'db>) -> Type<'db>,
) -> Type<'db> {
    let widened = RefCell::new(Vec::new());
    any_over_type(db, env, ty, false, |nested| {
        if let Type::TypeVar(bound_typevar) = nested
            && !widened.borrow().contains(&bound_typevar)
            && widen(bound_typevar)
        {
            widened.borrow_mut().push(bound_typevar);
        }
        false
    });

    widened
        .into_inner()
        .into_iter()
        .fold(ty, |ty, bound_typevar| {
            ty.apply_type_mapping(
                db,
                env,
                &TypeMapping::ApplySpecialization(ApplySpecialization::Single(
                    bound_typevar,
                    replacement(bound_typevar),
                    AliasPolicy::Expand,
                )),
                TypeContext::default(),
            )
        })
}

/// The part of `raised` that no type in `caught` handles, or `None` when it is
/// caught entirely.
///
/// A union is filtered element-wise, so `except TypeError` around code raising
/// `TypeError | ValueError` leaves `ValueError` behind rather than nothing or
/// everything.
fn escaping<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    raised: Type<'db>,
    caught: &[Type<'db>],
) -> Option<Type<'db>> {
    if raised.is_never() {
        return None;
    }

    let escaped = UnionType::from_elements(
        db,
        env,
        union_elements(db, raised).into_iter().filter(|element| {
            // a dynamic member is an unknown exception, not a known one: it is
            // what `raises ...` declares, and what an unreadable `raise` leaves
            // behind. reporting it would be reporting the absence of knowledge
            !element.is_dynamic()
                && !caught
                    .iter()
                    .any(|caught| element.is_assignable_to(db, env, *caught))
        }),
    );

    (!escaped.is_never()).then_some(escaped)
}

/// The part of `raised` that gets past every level of `caught`, innermost last,
/// or `None` when nothing does.
///
/// Each member of `raised` meets a level's clauses in order. One that stops it
/// ends its way out, and one that re-raises it sends it on to the next level out,
/// so a later clause of the same `try` only sees the part the re-raising one
/// cannot take: `except TypeError: raise` followed by `except Exception: pass`
/// lets out only the `TypeError` of an `Exception`.
fn escaping_catches<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    raised: Type<'db>,
    caught: &[CatchLevel<'db>],
) -> Option<Type<'db>> {
    let mut parts: Vec<Type<'db>> = union_elements(db, raised)
        .into_iter()
        .filter(|part| !part.is_dynamic())
        .collect();
    for level in caught.iter().rev() {
        parts = parts
            .into_iter()
            .flat_map(|part| through_level(db, env, part, level))
            .collect();
    }
    let escaped = UnionType::from_elements(db, env, parts);
    (!escaped.is_never()).then_some(escaped)
}

/// What of `part` gets past the clauses of one level.
fn through_level<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    part: Type<'db>,
    level: &[Catch<'db>],
) -> Vec<Type<'db>> {
    let mut reraised = Vec::new();
    let mut remaining = part;
    for catch in level {
        match *catch {
            Catch::Stops(stops) => {
                if remaining.is_assignable_to(db, env, stops) {
                    return reraised;
                }
            }
            Catch::Reraises(takes) => {
                if remaining.is_disjoint_from(db, env, takes) {
                    continue;
                }
                if remaining.is_assignable_to(db, env, takes) {
                    return vec![part];
                }
                reraised.push(
                    IntersectionBuilder::new(db, env)
                        .add_positive(remaining)
                        .add_positive(takes)
                        .build(),
                );
                remaining = IntersectionBuilder::new(db, env)
                    .add_positive(remaining)
                    .add_negative(takes)
                    .build();
            }
        }
    }
    // nothing stopped what was left, so every piece the clauses split off got
    // out too, and together they are the whole of it
    vec![part]
}

/// The members of `ty` when it is a union, and `ty` itself otherwise.
fn union_elements<'db>(db: &'db dyn Db, ty: Type<'db>) -> Vec<Type<'db>> {
    match ty {
        Type::Union(union) => union.elements(db).to_vec(),
        _ => vec![ty],
    }
}

/// Collect the [`ExceptionEffects`] of what `visit` walks: a function's body,
/// or a lambda's.
///
/// `expression_type` supplies inferred types for expressions in the body, and
/// `call_solution` what each call solved its callee's type parameters to. They
/// are callbacks so that the check for the function currently being inferred can
/// read that in-progress inference rather than re-entering it as a query.
fn collect_exception_effects<'a, 'db, F, G>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    visit: impl FnOnce(&mut EffectsCollector<'a, 'db, F, G>),
    expression_type: F,
    call_solution: G,
) -> ExceptionEffects<'db>
where
    F: Fn(&Expr) -> Type<'db>,
    G: Fn(&ast::ExprCall) -> Option<CallSolution<'db>>,
{
    let mut collector = EffectsCollector {
        db,
        env: env.clone(),
        expression_type,
        call_solution,
        caught: Vec::new(),
        handling: Vec::new(),
        throw_frames: Vec::new(),
        direct: Vec::new(),
        calls: Vec::new(),
        yields: Vec::new(),
    };
    visit(&mut collector);

    let thrown = collector
        .yields
        .iter()
        .map(|at| at.fates)
        .reduce(|fates, other| fates.join(db, env, other))
        .map(|fates| ThrownEffect {
            fates,
            yields: collector.yields.into_boxed_slice(),
        });
    ExceptionEffects {
        direct: collector.direct.into_boxed_slice(),
        calls: collector.calls.into_boxed_slice(),
        thrown,
    }
}

/// The `except` handler whose body encloses a bare `raise`, which decides what it
/// re-raises.
#[derive(Clone, Copy)]
enum Handling {
    /// an `except` handler: what it caught is recorded where it was raised, since
    /// a handler that re-raises does not count as catching it
    Except,
    /// an `except*` handler, which binds a regrouped group this analysis does not
    /// model, so it may re-raise anything
    ExceptStar,
}

/// What an `except` clause catches.
#[derive(Clone, Copy)]
pub(crate) struct HandlerCatches<'db> {
    /// what it catches whenever it is raised
    definite: Type<'db>,
    /// what it may catch
    possible: Type<'db>,
}

impl<'db> HandlerCatches<'db> {
    /// Whether the clause catches an exception of type `raised` that reaches it.
    pub(crate) fn catches(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        raised: Type<'db>,
    ) -> Truthiness {
        // a subtype and not only assignable, as a class nothing is known about may be any
        if raised.is_subtype_of(db, env, self.definite) {
            Truthiness::AlwaysTrue
        } else if raised.is_disjoint_from(db, env, self.possible) {
            Truthiness::AlwaysFalse
        } else {
            Truthiness::Ambiguous
        }
    }
}

/// One `except` clause around a `yield`, read for what it does with an exception
/// thrown in there.
struct ThrowHandler<'a, 'db> {
    catches: HandlerCatches<'db>,
    /// whether its body can re-raise what it caught, passing it on
    reraises: bool,
    body: &'a [Stmt],
    /// whether its body can finish without raising, so the generator carries on,
    /// worked out once a `yield` asks
    may_resume: OnceCell<bool>,
}

/// A statement whose body encloses a `yield`, read for what it does with an
/// exception thrown in there.
enum ThrowFrame<'a, 'db> {
    Try {
        handlers: Vec<ThrowHandler<'a, 'db>>,
        /// an `except*` clause, which regroups what it catches
        is_star: bool,
    },
    /// a `finally` body that can leave by `return`, `break` or `continue`, which
    /// discards whatever exception is in flight
    SwallowingFinally,
    With(ThrownFates<'db>),
}

struct EffectsCollector<'a, 'db, F, G> {
    db: &'db dyn Db,
    env: ProgramEnvironment<'db>,
    expression_type: F,
    call_solution: G,
    /// the `except` clauses and context managers currently enclosing the node
    /// being visited, innermost last
    caught: Vec<CatchLevel<'db>>,
    /// the handlers whose bodies enclose the node being visited, innermost last
    handling: Vec<Handling>,
    /// the statements whose bodies enclose the node being visited, innermost last
    throw_frames: Vec<ThrowFrame<'a, 'db>>,
    direct: Vec<RaiseEffect<'db>>,
    calls: Vec<CallEffect<'db>>,
    yields: Vec<YieldFates<'db>>,
}

impl<'a, 'db, F, G> EffectsCollector<'a, 'db, F, G>
where
    F: Fn(&Expr) -> Type<'db>,
    G: Fn(&ast::ExprCall) -> Option<CallSolution<'db>>,
{
    fn visit_try(&mut self, try_stmt: &'a ast::StmtTry) {
        let handlers: Vec<ThrowHandler<'a, 'db>> = try_stmt
            .handlers
            .iter()
            .map(|handler| {
                let ast::ExceptHandler::ExceptHandler(handler) = handler;
                ThrowHandler {
                    catches: handler_catches(
                        self.db,
                        &self.env,
                        handler
                            .type_
                            .as_deref()
                            .map(|class| (self.expression_type)(class)),
                    ),
                    reraises: reraises(&handler.body),
                    body: &handler.body,
                    may_resume: OnceCell::new(),
                }
            })
            .collect();

        // an `except*` clause does not simply catch what it names — what escapes
        // it is a regrouped `ExceptionGroup` — so it is treated as catching
        // nothing rather than pretending either way
        let level: CatchLevel<'db> = if try_stmt.is_star {
            Box::default()
        } else {
            handlers
                .iter()
                .map(|handler| {
                    if handler.reraises {
                        Catch::Reraises(handler.catches.possible)
                    } else {
                        Catch::Stops(handler.catches.definite)
                    }
                })
                .collect()
        };

        // the `finally` body is around everything else the statement runs
        let frames_depth = self.throw_frames.len();
        if leaves_suite(&try_stmt.finalbody) {
            self.throw_frames.push(ThrowFrame::SwallowingFinally);
        }

        self.caught.push(level);
        self.throw_frames.push(ThrowFrame::Try {
            handlers,
            is_star: try_stmt.is_star,
        });
        self.visit_body(&try_stmt.body);
        self.throw_frames.pop();
        self.caught.pop();

        for handler in &try_stmt.handlers {
            let ast::ExceptHandler::ExceptHandler(handler) = handler;
            if let Some(type_) = handler.type_.as_deref() {
                self.visit_expr(type_);
            }

            self.handling.push(if try_stmt.is_star {
                Handling::ExceptStar
            } else {
                Handling::Except
            });
            self.visit_body(&handler.body);
            self.handling.pop();
        }

        // `else` runs outside the protection of the handlers above
        self.visit_body(&try_stmt.orelse);
        self.throw_frames.truncate(frames_depth);
        self.visit_body(&try_stmt.finalbody);
    }

    /// A `with` statement swallows what its context managers always suppress, and
    /// raises what their enter and exit methods raise themselves.
    fn visit_with(&mut self, with: &'a ast::StmtWith) {
        let mode = EvaluationMode::from_is_async(with.is_async);
        let (enter, exit) = if with.is_async {
            ("__aenter__", "__aexit__")
        } else {
            ("__enter__", "__exit__")
        };

        let caught_depth = self.caught.len();
        let frames_depth = self.throw_frames.len();
        for item in &with.items {
            self.visit_expr(&item.context_expr);
            if let Some(target) = item.optional_vars.as_deref() {
                self.visit_expr(target);
            }

            let manager = (self.expression_type)(&item.context_expr);
            // an earlier item's manager protects a later item's enter and exit
            // methods, but not its own
            for name in [enter, exit] {
                if let Some(method) = manager_method(self.db, &self.env, manager, name) {
                    self.record_call(Callee::Function(method), None, item.range());
                }
            }

            let fates = manager_fates(self.db, &self.env, manager, mode);
            self.caught.push(Box::new([Catch::Stops(fates.suppresses)]));
            self.throw_frames.push(ThrowFrame::With(fates));
        }

        self.visit_body(&with.body);
        self.throw_frames.truncate(frames_depth);
        self.caught.truncate(caught_depth);
    }

    /// Record what the generator does with an exception thrown in at a `yield`,
    /// from the statements around it.
    ///
    /// `yield from` hands the exception to the iterator it delegates to, which
    /// may swallow anything and carry on; what it lets out meets the statements
    /// around it like anything else.
    fn record_yield(&mut self, delegates: bool, range: TextRange) {
        let db = self.db;
        let env = &self.env;
        let everything = KnownClass::BaseException.to_instance(db, env);

        let mut suppresses = Vec::new();
        let mut may_suppress = Vec::new();
        if delegates {
            may_suppress.push(everything);
        }
        for frame in self.throw_frames.iter().rev() {
            match frame {
                ThrowFrame::With(fates) => {
                    suppresses.push(fates.suppresses);
                    may_suppress.push(fates.may_suppress);
                }
                ThrowFrame::SwallowingFinally => may_suppress.push(everything),
                ThrowFrame::Try { handlers, is_star } => {
                    // a clause that re-raises passes on what it takes, so a later
                    // clause certainly catches only what no earlier re-raising
                    // one can take
                    let mut taken = Vec::new();
                    for handler in handlers {
                        if handler.reraises {
                            taken.push(handler.catches.possible);
                        } else {
                            suppresses.push(
                                taken
                                    .iter()
                                    .fold(
                                        IntersectionBuilder::new(db, env)
                                            .add_positive(handler.catches.definite),
                                        |builder, taken| builder.add_negative(*taken),
                                    )
                                    .build(),
                            );
                        }
                        let may_resume = handler
                            .may_resume
                            .get_or_init(|| !self.suite_always_raises(handler.body));
                        if !handler.reraises || *may_resume {
                            may_suppress.push(handler.catches.possible);
                            // an exception group thrown in may be split, and every
                            // part of it handled
                            if *is_star {
                                may_suppress
                                    .push(KnownClass::BaseExceptionGroup.to_instance(db, env));
                            }
                        }
                    }
                }
            }
        }

        let fates = ThrownFates::new(
            db,
            env,
            UnionType::from_elements(db, env, suppresses),
            UnionType::from_elements(db, env, may_suppress),
        );
        self.yields.push(YieldFates { fates, range });
    }

    /// Whether every way through `body` ends in an exception, so a handler with
    /// this body never lets the generator carry on.
    ///
    /// Only what is certain counts: a `raise`, an `if` whose every branch raises,
    /// and a call that never returns. Anything that leaves the suite another way
    /// — `return`, `break`, `continue` — comes first if it comes first.
    fn suite_always_raises(&self, body: &[Stmt]) -> bool {
        for stmt in body {
            match stmt {
                Stmt::Raise(_) => return true,
                Stmt::Return(_) | Stmt::Break(_) | Stmt::Continue(_) => return false,
                Stmt::If(if_stmt)
                    if if_stmt
                        .elif_else_clauses
                        .last()
                        .is_some_and(|clause| clause.test.is_none())
                        && self.suite_always_raises(&if_stmt.body)
                        && if_stmt
                            .elif_else_clauses
                            .iter()
                            .all(|clause| self.suite_always_raises(&clause.body)) =>
                {
                    return true;
                }
                Stmt::Expr(expr) if (self.expression_type)(&expr.value).is_never() => {
                    return true;
                }
                _ if leaves_suite(std::slice::from_ref(stmt)) => return false,
                _ => {}
            }
        }
        false
    }

    fn record_raise(&mut self, raise: &'a ast::StmtRaise) {
        let range = raise.range();
        let Some(exception) = raise.exc.as_deref() else {
            // a bare `raise` re-raises what the enclosing handler caught. outside any
            // handler it re-raises whatever the code calling this function is handling,
            // which this body cannot see, and only raises `RuntimeError` when that is
            // nothing: `def reraise(): raise` called from `except KeyError:` raises the
            // `KeyError`
            let raised = match self.handling.last() {
                Some(Handling::Except) => return,
                Some(Handling::ExceptStar) | None => KnownClass::BaseException,
            };
            self.record_escaping(raised.to_instance(self.db, &self.env), range);
            return;
        };

        self.visit_expr(exception);
        let raised = (self.expression_type)(exception);
        let raised = if raised.is_class_literal()
            && constructs_without_raising(self.db, &self.env, raised)
            && let Some(exact) = exact_instance(self.db, &self.env, raised)
        {
            // `raise ValueError` raises exactly a `ValueError`, so a clause naming
            // an unrelated class cannot catch it
            exact
        } else {
            self.exception_instance(raised)
        };
        self.record_escaping(raised, range);
    }

    /// Read `ty` as the exception instance it produces: `raise TypeError` names
    /// the class, `raise TypeError(...)` and `raise err` name an instance.
    fn exception_instance(&self, ty: Type<'db>) -> Type<'db> {
        let env = &self.env;
        if ty.is_assignable_to(
            self.db,
            env,
            KnownClass::BaseException.to_subclass_of(self.db, env),
        ) {
            ty.to_instance_approximation(self.db, env)
                .unwrap_or_else(|| KnownClass::BaseException.to_instance(self.db, env))
        } else {
            ty
        }
    }

    /// Record `raised` as raised at `range`, minus whatever the enclosing
    /// handlers catch.
    fn record_escaping(&mut self, raised: Type<'db>, range: TextRange) {
        if let Some(escaping) = escaping_catches(self.db, &self.env, raised, &self.caught) {
            self.direct.push(RaiseEffect {
                raised: escaping,
                range,
            });
        }
    }

    /// Record a call to `callee`, minus whatever the enclosing handlers catch.
    fn record_call(
        &mut self,
        callee: Callee<'db>,
        solution: Option<CallSolution<'db>>,
        range: TextRange,
    ) {
        self.calls.push(CallEffect {
            callee,
            solution,
            caught: self.caught.clone().into_boxed_slice(),
            range,
        });
    }
}

impl<'a, 'db, F, G> Visitor<'a> for EffectsCollector<'a, 'db, F, G>
where
    F: Fn(&Expr) -> Type<'db>,
    G: Fn(&ast::ExprCall) -> Option<CallSolution<'db>>,
{
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        match stmt {
            // a nested function does not run where it is defined; its own body is
            // analysed when something calls it. its decorators and defaults do run
            Stmt::FunctionDef(function) => {
                for decorator in &function.decorator_list {
                    self.visit_expr(&decorator.expression);
                }
                for default in function
                    .parameters
                    .iter_non_variadic_params()
                    .filter_map(|param| param.default.as_deref())
                {
                    self.visit_expr(default);
                }
            }

            Stmt::Raise(raise) => {
                self.record_raise(raise);
                if let Some(cause) = raise.cause.as_deref() {
                    self.visit_expr(cause);
                }
            }

            Stmt::Assert(assert) => {
                walk_stmt(self, stmt);
                self.record_escaping(
                    KnownClass::AssertionError.to_instance(self.db, &self.env),
                    assert.range(),
                );
            }

            Stmt::Try(try_stmt) => self.visit_try(try_stmt),

            Stmt::With(with) => self.visit_with(with),

            _ => walk_stmt(self, stmt),
        }
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        match expr {
            // a lambda body does not run where it is written, but its parameter
            // defaults are evaluated there
            Expr::Lambda(lambda) => {
                for default in lambda
                    .parameters
                    .iter()
                    .flat_map(|parameters| parameters.iter_non_variadic_params())
                    .filter_map(|param| param.default.as_deref())
                {
                    self.visit_expr(default);
                }
                return;
            }
            Expr::Call(call) => {
                let callees = callees(self.db, (self.expression_type)(&call.func));
                if !callees.is_empty() {
                    let solution = (self.call_solution)(call);
                    for callee in callees {
                        let solution = match callee {
                            Callee::Function(function) => solution
                                .and_then(|solution| solution.of_function(self.db, function)),
                            Callee::Signature(_) => solution,
                        };
                        self.record_call(callee, solution, call.range());
                    }
                }
            }
            Expr::Yield(_) => self.record_yield(false, expr.range()),
            Expr::YieldFrom(_) => self.record_yield(true, expr.range()),
            _ => {}
        }

        walk_expr(self, expr);
    }
}

/// What an `except` clause naming a value of type `class` catches, or a bare `except:`, which
/// catches everything.
pub(crate) fn handler_catches<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: Option<Type<'db>>,
) -> HandlerCatches<'db> {
    match class {
        Some(class) => class_catches(db, env, class),
        None => {
            let everything = KnownClass::BaseException.to_instance(db, env);
            HandlerCatches {
                definite: everything,
                possible: everything,
            }
        }
    }
}

/// What an `except` clause naming a value of type `ty` catches.
///
/// A class written out is caught whenever it is raised. A value typed
/// `type[OSError]` may hold any subclass, so it may catch an `OSError` but is
/// certain to catch nothing, and anything else may be anything at all.
fn class_catches<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> HandlerCatches<'db> {
    let members: Vec<HandlerCatches<'db>> = if ty.is_dynamic() {
        return HandlerCatches {
            definite: ty,
            possible: ty,
        };
    } else if let Type::Union(union) = ty {
        union
            .elements(db)
            .iter()
            .map(|member| class_catches(db, env, *member))
            .collect()
    } else if let Some(tuple) = ty.tuple_instance_spec(db, env) {
        tuple
            .iter_element_types(db)
            .map(|member| class_catches(db, env, member))
            .collect()
    } else {
        let everything = KnownClass::BaseException.to_instance(db, env);
        if !ty.is_assignable_to(db, env, KnownClass::BaseException.to_subclass_of(db, env)) {
            return HandlerCatches {
                definite: Type::Never,
                possible: everything,
            };
        }
        let possible = ty.to_instance_approximation(db, env).unwrap_or(everything);
        let written = ty.is_class_literal() || matches!(ty, Type::GenericAlias(_));
        return HandlerCatches {
            definite: if written { possible } else { Type::Never },
            possible,
        };
    };
    HandlerCatches {
        definite: UnionType::from_elements(db, env, members.iter().map(|m| m.definite)),
        possible: UnionType::from_elements(db, env, members.iter().map(|m| m.possible)),
    }
}

/// Whether `body`, an `except` handler's body, can re-raise what the handler
/// caught with a bare `raise`.
///
/// A bare `raise` in a nested handler re-raises what that handler caught, and one
/// in a nested function or class runs somewhere else entirely, so neither counts.
fn reraises(body: &[Stmt]) -> bool {
    #[derive(Default)]
    struct Finder {
        found: bool,
    }

    impl Visitor<'_> for Finder {
        fn visit_stmt(&mut self, stmt: &Stmt) {
            match stmt {
                Stmt::Raise(raise) if raise.exc.is_none() => self.found = true,
                Stmt::FunctionDef(_) | Stmt::ClassDef(_) => {}
                Stmt::Try(try_stmt) => {
                    self.visit_body(&try_stmt.body);
                    self.visit_body(&try_stmt.orelse);
                    self.visit_body(&try_stmt.finalbody);
                }
                _ => walk_stmt(self, stmt),
            }
        }

        fn visit_expr(&mut self, _expr: &Expr) {}
    }

    let mut finder = Finder::default();
    finder.visit_body(body);
    finder.found
}

/// Whether control can leave `body` by `return`, `break` or `continue`.
///
/// This over-approximates: a `break` or `continue` belonging to a loop inside
/// `body` counts too.
fn leaves_suite(body: &[Stmt]) -> bool {
    #[derive(Default)]
    struct Finder {
        found: bool,
    }

    impl Visitor<'_> for Finder {
        fn visit_stmt(&mut self, stmt: &Stmt) {
            match stmt {
                Stmt::Return(_) | Stmt::Break(_) | Stmt::Continue(_) => self.found = true,
                Stmt::FunctionDef(_) | Stmt::ClassDef(_) => {}
                _ => walk_stmt(self, stmt),
            }
        }

        fn visit_expr(&mut self, _expr: &Expr) {}
    }

    let mut finder = Finder::default();
    finder.visit_body(body);
    finder.found
}

/// What a call to a value of type `callee` calls, read for what it raises.
///
/// A function is followed into its body, and is returned whole rather than as a
/// single overload: which overload a call matched is not known here, so
/// resolution unions over all of them. It is the function's type rather than its
/// literal, which is what carries any specialization it went through on the way
/// to the call. Any other callable says what it raises in its signature, and a
/// union may call any of its members.
///
/// A callable type with overloads is read like an overloaded function: as any of
/// them, since which one a call matched is not known here. An overload that says
/// nothing adds nothing, as a callable that says nothing does: what it raises is
/// unknown, and an unknown exception is never reported, so the set reported for
/// the call is the one its other overloads name.
///
/// Constructor calls and callables that say nothing are left alone: this analysis
/// reports nothing rather than guessing at a set it cannot see.
fn callees<'db>(db: &'db dyn Db, callee: Type<'db>) -> Vec<Callee<'db>> {
    let function = match callee {
        Type::FunctionLiteral(function) => function,
        Type::BoundMethod(method) => match method.function(db) {
            Some(function) => function,
            None => return Vec::new(),
        },
        Type::Callable(callable) => {
            return callable
                .signatures(db)
                .overloads
                .iter()
                .filter(|signature| !matches!(signature.raises, SignatureRaises::Unstated))
                .map(|signature| Callee::Signature(signature.raises))
                .collect();
        }
        Type::Union(union) => {
            return union
                .elements(db)
                .iter()
                .flat_map(|member| callees(db, *member))
                .collect();
        }
        _ => return Vec::new(),
    };

    // a dunder is reached through implicit dispatch far more often than through a
    // written call, and this analysis only sees the written ones. reporting the
    // visible half of a set would be worse than reporting none of it
    if is_dunder(function.literal(db).last_definition.name(db)) {
        return Vec::new();
    }
    vec![Callee::Function(function)]
}

/// basedpython: report an override that can raise more than the method it
/// overrides.
///
/// A call is checked against the type it can see, so when a base method cannot
/// raise, nothing at a call on the base type says an exception can escape — yet
/// a subclass substituted for it can still raise. Bounding every override by its
/// base closes that hole, at the cost of making a base method's exception set
/// part of its contract, so it is off by default.
pub(super) fn check_override_raises<'db>(
    context: &InferContext<'db, '_>,
    member: &str,
    subclass_function: FunctionType<'db>,
    superclass_function: FunctionType<'db>,
    superclass: ClassType<'db>,
) {
    let env = context.program_environment();
    let db = context.db();
    // python has no clause to answer the lint with, so only a basedpython override is
    // held to its base
    if !context.file().source_type(db).is_basedpython() {
        return;
    }
    // resolving both sets walks two call graphs, so do nothing at all unless the
    // strictness option asked for it
    if !context.is_lint_enabled(&OVERRIDE_RAISE) {
        return;
    }

    // the base method is the one the subclass inherits, specialized by whatever the
    // subclass wrote for the base's type parameters (`class FileReader(Reader[OSError])`)
    let (allowed, allowed_fates) = split_fates(
        db,
        env,
        function_type_raised_exceptions(db, env, superclass_function),
    );
    let (raised, raised_fates) = split_fates(
        db,
        env,
        function_type_raised_exceptions(db, env, subclass_function),
    );

    let overriding = subclass_function.literal(db).last_definition;
    let range = overriding.spans(db).signature.range().unwrap_or_else(|| {
        subclass_function
            .node(db, context.file(), context.module())
            .range
    });
    let base = superclass.name(db);
    let base_signature = Annotation::secondary(
        superclass_function
            .literal(db)
            .last_definition
            .spans(db)
            .signature,
    );

    if let Some(extra) = escaping(db, env, raised, &[allowed])
        && let Some(builder) = context.report_lint(&OVERRIDE_RAISE, range)
    {
        let mut diagnostic = builder.into_diagnostic(format_args!(
            "`{member}` can raise `{}`, which the method it overrides cannot",
            as_written(db, env, extra).display(db, env)
        ));
        diagnostic.annotate(if allowed.is_never() {
            base_signature
                .clone()
                .message(format_args!("`{base}.{member}` cannot raise"))
        } else {
            base_signature.clone().message(format_args!(
                "`{base}.{member}` raises only `{}`",
                as_written(db, env, allowed).display(db, env)
            ))
        });
    }

    // what a generator does with an exception thrown in is what a manager built from
    // the base method swallows, so an override may swallow no more and suppress no
    // less
    let Some(allowed_fates) = allowed_fates else {
        return;
    };
    let raised_fates = raised_fates.unwrap_or_else(ThrownFates::pass_through);
    for mismatch in fates_mismatches(db, env, raised_fates, allowed_fates) {
        let Some(builder) = context.report_lint(&OVERRIDE_RAISE, range) else {
            return;
        };
        let mut diagnostic = builder.into_diagnostic(match mismatch {
            FatesMismatch::Swallows(swallowed) => format!(
                "`{member}` can swallow `{}` thrown in, which the method it overrides cannot",
                swallowed.display(db, env)
            ),
            FatesMismatch::LetsThrough(escapes) => format!(
                "`{member}` can let `{}` thrown in escape, which the method it overrides suppresses",
                escapes.display(db, env)
            ),
        });
        diagnostic.annotate(base_signature.clone().message(format_args!(
            "`{base}.{member}` raises `{}`",
            allowed_fates.to_type(db, env).display(db, env)
        )));
    }
}

/// basedpython entry point: check `function`'s body against what it is allowed
/// to raise.
///
/// The set is bounded by the `raises` clause when there is one, and by nothing
/// at all otherwise — an undeclared function simply propagates to its callers.
/// The one exception is `main`, the program entry point, which has no caller to
/// propagate to.
pub(super) fn check_function_exceptions<'db, 'ast>(
    context: &InferContext<'db, 'ast>,
    function: &'ast ast::StmtFunctionDef,
    body_scope: ScopeId<'db>,
    definition: Definition<'db>,
    expression_type: impl Fn(&Expr) -> Type<'db>,
    call_solution: impl Fn(&ast::ExprCall) -> Option<CallSolution<'db>>,
) {
    let env = context.program_environment();
    let db = context.db();
    if !context.file().source_type(db).is_basedpython() {
        return;
    }

    // the clause belongs to the definition, not to the body being inferred here,
    // so its type comes from that definition's own (deferred) inference
    let declared = function
        .raises
        .as_deref()
        .map(|raises| (raises, declared_clause_type(db, definition, raises)));

    let mut declared_fates = None;
    if let Some((clause, declared)) = declared {
        let (exceptions, fates) = split_fates(db, env, declared);
        if has_yield_member(db, env, declared) {
            check_fates_have_a_throw(context, function, body_scope, definition, clause);
            check_fates_are_ordered(context, clause, declared);
        }
        check_raises_clause_is_exceptions(context, clause, exceptions);
        declared_fates = Some(fates.unwrap_or_else(ThrownFates::pass_through));
    }

    let allowed = match declared {
        Some((_, declared)) => vec![without_fates(db, env, declared)],
        // an undeclared function propagates to its callers, except for `main`,
        // which has none
        None if is_entry_point(db, function, body_scope) => Vec::new(),
        None => return,
    };

    let effects = collect_exception_effects(
        db,
        env,
        |collector| collector.visit_body(&function.body),
        expression_type,
        call_solution,
    );
    if effects.is_empty() {
        return;
    }

    if let (Some(declared_fates), Some(thrown)) = (declared_fates, &effects.thrown) {
        for at in &thrown.yields {
            report_undeclared_fates(context, function, at.fates, declared_fates, at.range);
        }
    }

    let visible = visible_binding_contexts(db, context.program_file(), body_scope);
    let site = CallSite {
        body_scope,
        visible: &visible,
        // this runs inside the body's own inference, so a call back into an
        // undeclared function here cannot be resolved without re-entering it
        resolves_recursion: declared.is_some(),
    };
    for (range, escaped) in escaping_sites(db, env, &effects, &site, &allowed) {
        let name = &function.name.id;
        if declared.is_some() {
            let Some(builder) = context.report_lint(&UNDECLARED_RAISE, range) else {
                continue;
            };
            builder.into_diagnostic(format_args!(
                "`{name}` can raise `{}`, which its `raises` clause does not include",
                as_written(db, env, escaped).display(db, env)
            ));
        } else {
            let Some(builder) = context.report_lint(&UNHANDLED_EXCEPTION, range) else {
                continue;
            };
            builder.into_diagnostic(format_args!(
                "`{}` can escape `{name}`, the entry point",
                as_written(db, env, escaped).display(db, env)
            ));
        }
    }
}

/// basedpython: check a callable type's `raises` clause, `set`, as a function's is
/// checked: it has to describe exceptions, and a `Yield` member needs a callable
/// whose result, `returns`, may be a generator to throw into.
pub(super) fn check_callable_raises_clause<'db, 'ast>(
    context: &InferContext<'db, 'ast>,
    clause: &'ast Expr,
    set: Type<'db>,
    returns: Type<'db>,
) {
    let env = context.program_environment();
    let db = context.db();
    let (exceptions, _) = split_fates(db, env, set);
    check_raises_clause_is_exceptions(context, clause, exceptions);
    if !has_yield_member(db, env, set) {
        return;
    }
    check_fates_are_ordered(context, clause, set);
    if !may_be_a_generator(db, env, returns)
        && let Some(builder) = context.report_lint(&INVALID_RAISES_CLAUSE, clause)
    {
        let mut diagnostic = builder.into_diagnostic(format_args!(
            "a callable returning `{}` is not a generator, so nothing is thrown in for `Yield` to describe",
            returns.display(db, env)
        ));
        diagnostic.info("`Yield` describes an exception thrown in at a `yield`");
    }
}

/// Whether a callable returning `returns` may hand back a generator, and so be thrown into.
///
/// It may when what it returns is declared as a generator, or as something a generator is:
/// `-> Generator[int]`, `-> Iterator[int]`, `-> object`, or a type nothing is known about. A
/// return type no generator is, such as `-> int` or `-> None`, says the call hands back
/// something else, and a callable that never returns hands back nothing at all.
fn may_be_a_generator<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    returns: Type<'db>,
) -> bool {
    if returns.is_never() {
        return false;
    }
    let generators = [
        KnownClass::Generator.to_instance(db, env),
        KnownClass::AsyncGenerator.to_instance(db, env),
    ];
    generators.iter().any(|generator| {
        generator.is_assignable_to(db, env, returns)
            || returns.is_assignable_to(db, env, *generator)
    })
}

/// The exception set a `raises` clause declares.
fn declared_clause_type<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    clause: &Expr,
) -> Type<'db> {
    if clause.is_ellipsis_literal_expr() {
        Type::unknown()
    } else {
        definition_expression_type(db, definition, clause)
    }
}

/// Report a `Yield` member in the clause of a function that is not a generator,
/// which has no `yield` for an exception to be thrown in at.
///
/// A declaration in a stub has no body to tell, so there it is enough that what
/// it returns may be a generator, as for a callable type.
fn check_fates_have_a_throw<'db, 'ast>(
    context: &InferContext<'db, 'ast>,
    function: &'ast ast::StmtFunctionDef,
    body_scope: ScopeId<'db>,
    definition: Definition<'db>,
    clause: &'ast Expr,
) {
    let db = context.db();
    let env = context.program_environment();
    let index = semantic_index(db, context.program_file());
    if body_scope.file_scope_id(db).is_generator_function(index) {
        return;
    }
    if context.in_stub()
        && let Some(returns) = function.returns.as_deref()
        && may_be_a_generator(db, env, definition_expression_type(db, definition, returns))
    {
        return;
    }
    let Some(builder) = context.report_lint(&INVALID_RAISES_CLAUSE, clause) else {
        return;
    };
    let returns_a_generator = function.returns.as_deref().is_some_and(|returns| {
        may_be_a_generator(db, env, definition_expression_type(db, definition, returns))
    });
    let mut diagnostic = if returns_a_generator {
        let mut diagnostic = builder.into_diagnostic(format_args!(
            "`{}` is not a generator function, so its body does not show what the generator it \
             returns does with an exception thrown in",
            function.name.id
        ));
        diagnostic.info(
            "what is thrown into a generator is decided by the generator function it came from, \
             whose own `raises` clause says what it does",
        );
        diagnostic
    } else {
        builder.into_diagnostic(format_args!(
            "`{}` is not a generator, so nothing is thrown in for `Yield` to describe",
            function.name.id
        ))
    };
    diagnostic.info("`Yield` describes an exception thrown in at a `yield`");
    if matches!(function.name.id.as_str(), "__exit__" | "__aexit__") {
        diagnostic.help(
            "an exit method swallows the exception in flight by returning true, which a \
             guard on that exception says: `-> value is KeyError`",
        );
    }
}

/// Report a `Yield` member whose `MaySuppress` leaves out something its
/// `Suppresses` always swallows, which no generator can do.
fn check_fates_are_ordered<'db, 'ast>(
    context: &InferContext<'db, 'ast>,
    clause: &'ast Expr,
    declared: Type<'db>,
) {
    let env = context.program_environment();
    let db = context.db();
    for element in union_elements(db, declared) {
        let Some(specialization) = element.known_specialization(db, env, KnownClass::Yield) else {
            continue;
        };
        let [suppresses, may_suppress] = specialization.types(db) else {
            continue;
        };
        // two type parameters are ordered only by what a caller picks for them
        let names_a_parameter = |ty: Type<'db>| {
            any_over_type(db, env, ty, false, |nested| {
                matches!(nested, Type::TypeVar(_))
            })
        };
        if names_a_parameter(*suppresses) || names_a_parameter(*may_suppress) {
            continue;
        }
        if let Some(left_out) = escaping(db, env, *suppresses, &[*may_suppress])
            && let Some(builder) = context.report_lint(&INVALID_RAISES_CLAUSE, clause)
        {
            let mut diagnostic = builder.into_diagnostic(format_args!(
                "`MaySuppress` leaves out `{}`, which `Suppresses` always swallows",
                left_out.display(db, env)
            ));
            diagnostic.info("what may be swallowed includes what always is");
        }
    }
}

/// How a body's fates break a declaration's.
enum FatesMismatch<'db> {
    /// it can swallow these, which the declaration does not allow
    Swallows(Type<'db>),
    /// it can let these escape, which the declaration says it suppresses
    LetsThrough(Type<'db>),
}

/// How `fates` breaks `declared`: nothing when it fits.
fn fates_mismatches<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    fates: ThrownFates<'db>,
    declared: ThrownFates<'db>,
) -> Vec<FatesMismatch<'db>> {
    if fates.fits(db, env, declared) {
        return Vec::new();
    }
    let swallowed = escaping(db, env, fates.may_suppress, &[declared.may_suppress])
        .map(FatesMismatch::Swallows);
    let escapes =
        escaping(db, env, declared.suppresses, &[fates.suppresses]).map(FatesMismatch::LetsThrough);
    swallowed.into_iter().chain(escapes).collect()
}

/// Report where a generator handles an exception thrown in at the `yield` at
/// `range` differently from what its `raises` clause says.
fn report_undeclared_fates<'db>(
    context: &InferContext<'db, '_>,
    function: &ast::StmtFunctionDef,
    fates: ThrownFates<'db>,
    declared: ThrownFates<'db>,
    range: TextRange,
) {
    let env = context.program_environment();
    let db = context.db();
    let name = &function.name.id;
    for mismatch in fates_mismatches(db, env, fates, declared) {
        let Some(builder) = context.report_lint(&UNDECLARED_RAISE, range) else {
            return;
        };
        builder.into_diagnostic(match mismatch {
            FatesMismatch::Swallows(swallowed) => format!(
                "`{name}` can swallow `{}` thrown in at a `yield`, which its `raises` clause does not allow",
                swallowed.display(db, env)
            ),
            FatesMismatch::LetsThrough(escapes) => format!(
                "`{name}` can let `{}` thrown in at a `yield` escape, which its `raises` clause says it suppresses",
                escapes.display(db, env)
            ),
        });
    }
}

/// Report a `raises` clause that cannot describe any exception at all.
///
/// The test is overlap rather than assignability, so a negated set such as
/// `raises not TypeError` — which does contain exceptions, among other things —
/// is accepted while `raises int` is not. `declared` is the clause without its
/// `Yield` member, so a clause of nothing else is `Never` here and valid.
fn check_raises_clause_is_exceptions<'db, 'ast>(
    context: &InferContext<'db, 'ast>,
    clause: &'ast Expr,
    declared: Type<'db>,
) {
    let env = context.program_environment();
    let db = context.db();
    if declared.is_never() || declared.is_dynamic() {
        return;
    }
    if declared.is_disjoint_from(db, env, KnownClass::BaseException.to_instance(db, env)) {
        if let Some(builder) = context.report_lint(&INVALID_RAISES_CLAUSE, clause) {
            builder.into_diagnostic(format_args!(
                "`{}` contains no exception, so nothing can satisfy this `raises` clause",
                declared.display(db, env)
            ));
        }
        return;
    }

    check_raises_clause_type_parameters(context, clause, declared);
}

/// Report a type parameter in a `raises` clause that a caller could pick a
/// non-exception for.
///
/// A type parameter stands for one type the caller chooses, so `raises T` says
/// something about exceptions only when every type `T` can be is an exception.
/// That is what its declaration says: `def f[T: OSError](...) raises T` and
/// `def f[T in (KeyError, IndexError)](...) raises T` both hold, while a
/// parameter with no bound at all can be `int` as easily as `OSError`.
///
/// Only a member of the set itself has to be an exception. A parameter inside one
/// — `raises E[X]` for `class E[X](Exception)` — is a type argument of an
/// exception, and says nothing about what is raised.
fn check_raises_clause_type_parameters<'db, 'ast>(
    context: &InferContext<'db, 'ast>,
    clause: &'ast Expr,
    declared: Type<'db>,
) {
    let env = context.program_environment();
    let db = context.db();
    let exception = KnownClass::BaseException.to_instance(db, env);

    for element in union_elements(db, declared) {
        let Type::TypeVar(bound_typevar) = element else {
            continue;
        };
        let typevar = bound_typevar.typevar(db);
        // a parameter may also stand for the fates of what is thrown in, which is
        // how a callable type passes a generator's on
        if without_fates(db, env, typevar.declared_ceiling(db, env))
            .is_assignable_to(db, env, exception)
        {
            continue;
        }

        let range = union_operand_named(clause, typevar.name(db)).unwrap_or(clause);
        let Some(builder) = context.report_lint(&INVALID_RAISES_CLAUSE, range) else {
            continue;
        };
        let name = element.display(db, env);
        let mut diagnostic = builder.into_diagnostic(format_args!(
            "`{name}` is not always an exception, so it cannot appear in a `raises` clause"
        ));
        match typevar.bound_or_constraints(db, env) {
            None => diagnostic.info(format_args!("`{name}` has no bound")),
            Some(TypeVarBoundOrConstraints::UpperBound(bound)) => diagnostic.info(format_args!(
                "`{name}` is bounded by `{}`",
                bound.display(db, env)
            )),
            Some(TypeVarBoundOrConstraints::Constraints(constraints)) => {
                if let Some(constraint) = constraints
                    .elements(db)
                    .iter()
                    .find(|constraint| !constraint.is_assignable_to(db, env, exception))
                {
                    diagnostic.info(format_args!(
                        "`{name}` can be `{}`",
                        constraint.display(db, env)
                    ));
                }
            }
        }
    }
}

/// The top-level `|` operand of `clause` that is the bare name `name`, if any.
fn union_operand_named<'e>(clause: &'e Expr, name: &str) -> Option<&'e Expr> {
    match clause {
        Expr::BinOp(ast::ExprBinOp {
            left,
            op: ast::Operator::BitOr,
            right,
            ..
        }) => union_operand_named(left, name).or_else(|| union_operand_named(right, name)),
        Expr::Name(named) if named.id.as_str() == name => Some(clause),
        _ => None,
    }
}

/// The runtime test for a function's declared exception set, for a guard on the
/// lowered function.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RaisesRuntimeTarget {
    /// The `isinstance` target with every type parameter widened to its declared
    /// ceiling — what the guard tests when nothing says which type the caller
    /// chose.
    pub ceiling: RuntimeSpelling,
    /// How to build the exact target at the call, when the clause names a type
    /// parameter that carries a runtime value.
    pub resolved: Option<ResolvedRaisesTarget>,
}

/// The `isinstance` target for a clause naming type parameters that carry a
/// runtime value, spelled in terms of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRaisesTarget {
    /// The target, with each of those parameters spelled by its name.
    pub expression: RuntimeSpelling,
    /// The guarded function's own reified parameters, read off the specialization
    /// it is called through.
    pub own: Vec<String>,
    /// Its class's reified parameters, read off the instance the method is
    /// called on.
    pub receiver: Vec<String>,
}

/// The runtime test for `function`'s declared exception set.
///
/// `None` when there is no faithful runtime test — a gradual clause, or a set
/// whose members have no runtime spelling (a negation, a protocol). `Never`
/// becomes the empty tuple, which no exception is an instance of.
///
/// A type parameter has no runtime spelling of its own: which exception it is
/// was chosen by the caller, and the guard runs inside the callee. What the
/// declaration always states is the parameter's ceiling, and every value it can
/// take is one of those, so that is the test the guard can always make — it
/// never rejects an exception the clause allows, and still catches one it does
/// not. A reified parameter does carry its value, and where the guard can read
/// it, it tests that instead.
pub fn declared_raises_runtime_target<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: ruff_db::files::File,
    definition: Definition<'db>,
) -> Option<RaisesRuntimeTarget> {
    // the guard sits directly on the `def`, below any decorator, so it is the
    // function as written that it guards
    let inference = infer_definition_types(db, definition);
    let function = inference
        .undecorated_type()
        .unwrap_or_else(|| inference.binding_type(definition));
    let Type::FunctionLiteral(function) = function else {
        return None;
    };
    let overload = function.literal(db).last_definition;
    let declared = declared_exceptions(db, overload)?;
    if declared.is_dynamic() {
        return None;
    }

    // a generator's guard lets through what is thrown in at its `yield`, so it
    // tests only what the generator raises itself. anything else is not a
    // generator, so a `Yield` member in its clause is already an error
    let (declared, fates) = split_fates(db, env, declared);
    if fates.is_some()
        && !overload
            .body_scope(db)
            .file_scope_id(db)
            .is_generator_function(semantic_index(db, overload.program_file(db)))
    {
        return None;
    }
    if declared.is_never() {
        return Some(RaisesRuntimeTarget {
            ceiling: RuntimeSpelling::text("()"),
            resolved: None,
        });
    }

    let ceiling = crate::types::soundness::runtime_check_target(
        db,
        env,
        file,
        widen_to_ceilings(db, env, declared),
    )?;

    Some(RaisesRuntimeTarget {
        ceiling,
        resolved: resolved_runtime_target(db, env, file, overload, declared),
    })
}

/// Where a reified type parameter's value can be read, from inside the guard on a
/// function.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RuntimeSource {
    /// the guarded function's own parameter: its `generic` wrapper binds it for
    /// each call
    Own,
    /// the class parameter of a method with a receiver: the instance the method is
    /// called on carries it
    Receiver,
    /// an enclosing function's parameter: the guard is evaluated inside that
    /// function's call, where the value is already bound
    Closure,
}

/// The exact `isinstance` target for `declared`, when it names type parameters
/// the guard on `overload` can read the values of.
///
/// Each parameter is looked up by what binds it rather than by its name, which an
/// inner parameter can shadow. A parameter with no readable value — a class
/// parameter in a function nested in a method, whose first argument is not a
/// receiver, or anything not reified at all — is tested at its ceiling. Asking for
/// the value of a parameter that is not reified would mean reifying it, and
/// turning a check on must not change how the program is built.
fn resolved_runtime_target<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: ruff_db::files::File,
    overload: OverloadLiteral<'db>,
    declared: Type<'db>,
) -> Option<ResolvedRaisesTarget> {
    let sources = runtime_type_parameter_sources(db, overload);
    let source_of = |bound_typevar: BoundTypeVarInstance<'db>| {
        let name = bound_typevar.typevar(db).name(db);
        sources
            .iter()
            .find(|(context, _, _)| *context == bound_typevar.binding_context(db))
            .filter(|(_, _, reified)| reified.contains(name))
            .map(|(_, source, _)| *source)
    };

    let mut own = Vec::new();
    let mut receiver = Vec::new();
    let mut reads_any = false;
    let mut parts: Vec<RuntimeSpelling> = Vec::new();
    for element in union_elements(db, declared) {
        let part = match element {
            Type::TypeVar(bound_typevar) if let Some(source) = source_of(bound_typevar) => {
                let name = bound_typevar.typevar(db).name(db).to_string();
                let names = match source {
                    RuntimeSource::Own => Some(&mut own),
                    RuntimeSource::Receiver => Some(&mut receiver),
                    RuntimeSource::Closure => None,
                };
                if let Some(names) = names
                    && !names.contains(&name)
                {
                    names.push(name.clone());
                }
                reads_any = true;
                RuntimeSpelling::text(name)
            }
            element => crate::types::soundness::runtime_check_target(
                db,
                env,
                file,
                widen_to_ceilings(db, env, element),
            )?,
        };
        if !parts.contains(&part) {
            parts.push(part);
        }
    }

    if !reads_any {
        return None;
    }
    // isinstance accepts nested tuples, so a rendered union composes without
    // flattening
    let expression = match parts.len() {
        1 => parts.pop()?,
        _ => {
            let mut expression = RuntimeSpelling::text("(");
            expression.push(&RuntimeSpelling::join(parts, ", "));
            expression.push_str(")");
            expression
        }
    };
    Some(ResolvedRaisesTarget {
        expression,
        own,
        receiver,
    })
}

/// The binding contexts around `overload`'s body whose reified parameters the
/// guard can read, each with where it reads them and which of its parameters are
/// reified.
///
/// The reified sets are the ones the lowering reifies by: a function is wrapped
/// in `generic` exactly when its set is not empty, and a class decorated with
/// `generic_class` likewise.
fn runtime_type_parameter_sources<'db>(
    db: &'db dyn Db,
    overload: OverloadLiteral<'db>,
) -> Vec<(BindingContext<'db>, RuntimeSource, Vec<Name>)> {
    let module = parsed_module(db, overload.python_file(db)).load(db);
    let index = semantic_index(db, overload.program_file(db));
    let function = overload.node(db, overload.file(db), &module);
    let mut sources = vec![(
        BindingContext::from(overload.definition(db)),
        RuntimeSource::Own,
        reified_type_param_names(PySourceType::BasedPython, function),
    )];

    // the first class or function around the body decides whether this is a
    // method. a type-parameter scope may sit in between, and carries nothing
    let mut direct = true;
    for (_, scope) in index
        .ancestor_scopes(overload.body_scope(db).file_scope_id(db))
        .skip(1)
    {
        match scope.node() {
            NodeWithScopeKind::Class(class) => {
                if direct && method_receiver(function).is_some() {
                    sources.push((
                        index.expect_single_definition(db, class).into(),
                        RuntimeSource::Receiver,
                        reified_class_reads(PySourceType::BasedPython, class.node(&module)).names,
                    ));
                }
                direct = false;
            }
            NodeWithScopeKind::Function(enclosing) => {
                sources.push((
                    index.expect_single_definition(db, enclosing).into(),
                    RuntimeSource::Closure,
                    reified_type_param_names(PySourceType::BasedPython, enclosing.node(&module)),
                ));
                direct = false;
            }
            _ => {}
        }
    }
    sources
}

/// Whether `function` is the module's entry point — a `main` defined directly at
/// module level, which the lowering wires up to a `__main__` guard.
fn is_entry_point<'db>(
    db: &'db dyn Db,
    function: &ast::StmtFunctionDef,
    body_scope: ScopeId<'db>,
) -> bool {
    // a function body scope always has a parent, and the entry point's is the
    // module itself
    function.name.id == "main"
        && body_scope
            .scope(db)
            .parent()
            .is_some_and(ty_python_core::FileScopeId::is_global)
}
