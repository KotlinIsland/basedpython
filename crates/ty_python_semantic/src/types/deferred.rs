//! basedpython: deferred type-level operations
//!
//! basedpython folds operations on literals at the type level: `Array[1 + 1]` is
//! `Array[2]`, `1 < 2` is `Literal[True]`, `"ab".startswith("a")` is `Literal[True]`.
//! but when an operand still mentions a type parameter — as in the return annotation
//!
//! ```by
//! def extend[Dim: int](a: Array[Dim]) -> Array[Dim + 1]
//! ```
//!
//! the operation cannot be evaluated yet: `Dim` is unknown until the call is
//! specialized. eagerly reducing it would collapse `Dim + 1` to `int` and throw the
//! relationship away, so `extend(x)` for `x: Array[5]` would infer `Array[int]`
//! rather than `Array[6]`.
//!
//! [`DeferredType`] keeps such an operation symbolic. it behaves like its
//! [reduced](DeferredType::reduced) form (`int` for `Dim + 1`, `bool` for a
//! comparison) for every purpose — subtyping, display, member lookup — except
//! type-mapping: when a specialization substitutes the type parameter, the operation
//! is re-run against the substituted operands with the very same fold the value-level
//! inferrer uses, so `Dim + 1` with `Dim = 5` folds to `Literal[6]`.
//!
//! the same reasoning covers an *attribute type* — `T.a`, the type of member `a` on
//! whatever `T` turns out to be:
//!
//! ```by
//! class B[T: A1]:
//!     x: T.a
//! ```
//!
//! reducing it eagerly to `A1`'s `a` would make `B[A2]().x` read as `A1.a`'s type even
//! when `A2` redeclares `a`.
//!
//! this is one mechanism spanning every foldable operation kind (see
//! [`DeferredOperation`]); the fold for each kind is shared with value inference
//! rather than reimplemented here.

use std::cell::Cell;

use itertools::Itertools;
use ruff_python_ast as ast;
use ruff_python_ast::name::Name;
use rustc_hash::{FxHashMap, FxHashSet};
use salsa::plumbing::AsId;

use super::Type;
use super::infer::builder::binary_expressions::BinaryInferenceState;
use super::infer::{
    LiteralFolding, deferred_comparison, fold_tuple_concat, fold_tuple_multiplication,
    literal_binary_op, literal_unary_op,
};
use super::visitor::{
    self, TypeCollector, TypeVisitor, any_over_type, walk_type_with_recursion_guard,
};
use crate::types::call::{Argument, CallArgument, CallArguments};
use crate::types::callable::{CallableType, CallableTypeKind};
use crate::types::constraints::{ConstraintSetBuilder, max_constructor_and_typevar_depth};
use crate::types::function::FunctionType;
use crate::types::generics::AliasPolicy;
use crate::types::gradual::GradualReading;
use crate::types::inferred_signature::RETURN_TYPE_NESTING_LIMIT;
use crate::types::match_type::{MatchTypeOutcome, evaluate_match_type};
use crate::types::signatures::{CallableSignature, ParameterKind, Parameters};
use crate::types::tuple::TupleType;
use crate::types::type_fn::{TypeFnArguments, TypeFnOutcome, evaluate_type_fn, unevaluated_type};
use crate::types::typevar::TypeVarInstance;
use crate::types::typevar::{BoundTypeVarInstance, TypeVarSet};
use crate::types::{ApplyTypeMappingVisitor, ProgramEnvironment, TypeMapping, UnionType};
use crate::types::{KnownClass, KnownInstanceType, ParamSpecAttrKind, ParamSpecValue, TypeContext};
use crate::{Db, FxOrderMap, Program};

/// The kind of a [`DeferredType`]'s pending operation. Each variant fixes how many
/// operands the deferral carries and which value-level fold re-evaluates it.
// Unlike the Salsa handles in this module, this is a plain payload stored *inside*
// the interned struct, so its heap (an attribute type's member name) is the interned
// value's own and is derived rather than tracked separately.
#[derive(Clone, PartialEq, Eq, Hash, Debug, get_size2::GetSize)]
pub enum DeferredOperation {
    /// `left op right`; operands are `[left, right]`.
    Binary(ast::Operator),
    /// `op operand`; operands are `[operand]`.
    Unary(ast::UnaryOp),
    /// `left op right`; operands are `[left, right]`.
    Compare(ast::CmpOp),
    /// basedpython: `receiver.name` — an *attribute type*; operands are `[receiver]`.
    /// Unlike the arithmetic kinds this one is only ever built for a symbolic receiver,
    /// because that is the only receiver whose members cannot be resolved at definition
    /// time. It is what a type expression names as `T.a`, and also what a method member
    /// of a structural protocol reads back as, so that a call on it keeps its receiver.
    Attribute(Name),
    /// `callee(arg0, arg1, ...)`; operands are `[callee, arg0, arg1, ...]`, passed as the
    /// arguments here say, one for each operand after the callee. Covers method calls too —
    /// the callee is the (typevar-receiver) bound method.
    Call(Box<[CallTypeArgument]>),
    /// basedpython: `F[arg0, arg1, ...]` where `F` is a `type def`; operands are
    /// `[Type::FunctionLiteral(F), arg0, arg1, ...]`. Unlike the other kinds this
    /// one cannot be reduced by evaluating against upper bounds — running the
    /// function is the only way to know its result — so its reduced form is the
    /// function's declared return type instead (see `DeferredType::reduced`).
    TypeFn,
    /// basedpython: `M[arg0, arg1, ...]` where `M` is a match type; operands are
    /// `[Type::KnownInstance(TypeAliasType(M)), arg0, arg1, ...]`, with `M` left
    /// unspecialized so that only the arguments are substituted. Which `case`
    /// applies is undecidable until the arguments are known, so this one has no
    /// reduced form at all (see `DeferredType::reduced`).
    MatchType,
}

/// basedpython: how a [`DeferredOperation::Call`] passes one of its operands.
#[derive(Clone, PartialEq, Eq, Hash, Debug, get_size2::GetSize)]
pub enum CallTypeArgument {
    /// `F(A)`
    Positional,
    /// `F(*Ts)`; the operand is the type of the unpacked value, `tuple[*Ts]`.
    Variadic,
    /// `F(name=A)`
    Keyword(Name),
    /// `F(**Kwargs)`; the operand is the type of the unpacked mapping.
    Keywords,
    /// `F(**P)`: every parameter of `P`, which is the operand and a `ParamSpec` or a
    /// keyword-variadic pack. A body makes the call as `f(*args, **kwargs)`, with the `args` and
    /// `kwargs` of a `ParamSpec`, or as `f(**kwargs)` for a pack, which has no positional half.
    Parameters,
}

/// The operands and operation of a call of `callee` with `arguments`.
///
/// The order keyword arguments are written in doesn't change what a call means, so they are kept
/// in the order of their names: `F(a=A, b=B)` and `F(b=B, a=A)` are one type.
pub(crate) fn call_operation<'db>(
    callee: Type<'db>,
    arguments: impl IntoIterator<Item = (CallTypeArgument, Type<'db>)>,
) -> (DeferredOperation, Box<[Type<'db>]>) {
    let mut arguments: Vec<_> = arguments.into_iter().collect();
    arguments.sort_by(|(left, _), (right, _)| {
        let rank = |argument: &CallTypeArgument| match argument {
            CallTypeArgument::Positional | CallTypeArgument::Variadic => 0,
            CallTypeArgument::Keyword(_) => 1,
            CallTypeArgument::Keywords | CallTypeArgument::Parameters => 2,
        };
        rank(left)
            .cmp(&rank(right))
            .then_with(|| match (left, right) {
                (CallTypeArgument::Keyword(left), CallTypeArgument::Keyword(right)) => {
                    left.cmp(right)
                }
                _ => std::cmp::Ordering::Equal,
            })
    });
    let (kinds, types): (Vec<_>, Vec<_>) = arguments.into_iter().unzip();
    (
        DeferredOperation::Call(kinds.into_boxed_slice()),
        std::iter::once(callee).chain(types).collect(),
    )
}

/// The arguments of a [`DeferredOperation::Call`], from the operands after its callee.
///
/// A `ParamSpec` solved to an overloaded function's parameters stands for several parameter lists,
/// and each gives a call of its own.
pub(crate) fn call_type_arguments<'a, 'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    kinds: &'a [CallTypeArgument],
    types: &[Type<'db>],
) -> Vec<CallArguments<'a, 'db>> {
    let mut calls = vec![CallArguments::none()];
    for (kind, ty) in kinds.iter().zip(types) {
        let argument = match kind {
            CallTypeArgument::Positional => Argument::Positional,
            CallTypeArgument::Variadic => Argument::Variadic,
            CallTypeArgument::Keyword(name) => Argument::Keyword(name),
            CallTypeArgument::Keywords => Argument::Keywords,
            CallTypeArgument::Parameters => {
                let mut lists = Vec::new();
                push_parameter_lists(db, env, *ty, &mut lists);
                calls = calls
                    .iter()
                    .cartesian_product(&lists)
                    .map(|(call, list)| {
                        let mut call = call.clone();
                        for argument in list.iter() {
                            call.push_argument(argument.clone());
                        }
                        call
                    })
                    .collect();
                continue;
            }
        };
        for call in &mut calls {
            call.push(argument, *ty);
        }
    }
    calls
}

/// The arguments that pass every parameter of `pack`, once for each parameter list it stands for.
fn push_parameter_lists<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    pack: Type<'db>,
    lists: &mut Vec<CallArguments<'static, 'db>>,
) {
    let mut arguments = CallArguments::none();
    match pack.as_paramspec_value(db) {
        Some(ParamSpecValue::ParamSpec(paramspec)) => {
            for (argument, half) in [
                (Argument::Variadic, ParamSpecAttrKind::Args),
                (Argument::Keywords, ParamSpecAttrKind::Kwargs),
            ] {
                if half == ParamSpecAttrKind::Args && paramspec.is_keyword_variadic(db) {
                    continue;
                }
                arguments.push(
                    argument,
                    Type::TypeVar(paramspec.with_paramspec_attr(db, half)),
                );
            }
        }
        Some(ParamSpecValue::Callable(callable)) => {
            for signature in callable.signatures(db) {
                let mut arguments = CallArguments::none();
                push_parameters_as_arguments(db, env, signature.parameters(), &mut arguments);
                lists.push(arguments);
            }
            return;
        }
        Some(ParamSpecValue::Intersection(intersection)) => {
            for element in intersection.positive(db) {
                push_parameter_lists(db, env, *element, lists);
            }
            return;
        }
        None => {
            arguments.push(
                Argument::Variadic,
                Type::homogeneous_tuple(db, env, Type::unknown()),
            );
            arguments.push(Argument::Keywords, Type::unknown());
        }
    }
    lists.push(arguments);
}

/// What a call of `callee` as a [`DeferredOperation::Call`] writes it returns, or `None` when
/// `callee` can't be called that way.
fn try_call_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    callee: Type<'db>,
    kinds: &[CallTypeArgument],
    arguments: &[Type<'db>],
) -> Option<Type<'db>> {
    let results = call_type_arguments(db, env, kinds, arguments)
        .iter()
        .map(|arguments| {
            let mentioned: Vec<_> = arguments
                .iter()
                .filter_map(CallArgument::source_type)
                .collect();
            let mut bindings = callee.bindings(db, env);
            bindings.freshen_typevars_mentioned_in(db, env, &mentioned);
            bindings
                .match_parameters(db, env, arguments)
                .check_types(
                    db,
                    env,
                    &ConstraintSetBuilder::new(),
                    arguments,
                    TypeContext::default(),
                    &[],
                )
                .ok()
                .map(|bindings| bindings.return_type(db, env))
        })
        .collect::<Option<Vec<_>>>()?;
    Some(UnionType::from_elements(db, env, results))
}

/// Pass a value of each of `parameters`' types to the parameter itself.
fn push_parameters_as_arguments<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    parameters: &Parameters<'db>,
    arguments: &mut CallArguments<'_, 'db>,
) {
    let mut keywords = Vec::new();
    let mut keyword_variadic = None;
    for parameter in parameters {
        let ty = parameter.annotated_type();
        // `*args: *Ts`, `*args: *P` and their `**kwargs` say what the whole of `args` or `kwargs`
        // is, and any other annotation what each value in it is
        let is_whole = parameter.has_starred_annotation()
            || matches!(ty, Type::TypeVar(typevar) if typevar.paramspec_attr(db).is_some());
        match parameter.kind() {
            ParameterKind::PositionalOnly { .. } | ParameterKind::PositionalOrKeyword { .. } => {
                arguments.push(Argument::Positional, ty);
            }
            ParameterKind::Variadic { .. } => {
                let whole = match ty {
                    Type::TypeVar(typevar) if is_whole && typevar.is_typevartuple(db) => {
                        Type::tuple(TupleType::unpacked_typevartuple(db, env, typevar))
                    }
                    _ if is_whole => ty,
                    _ => Type::homogeneous_tuple(db, env, ty),
                };
                arguments.push(Argument::Variadic, whole);
            }
            ParameterKind::KeywordOnly { name, .. } => {
                keywords.push((name.clone(), ty, !parameter.has_default()));
            }
            ParameterKind::KeywordVariadic { .. } => {
                keyword_variadic = Some(match ty {
                    Type::TypeVar(pack)
                        if is_whole
                            && pack.is_keyword_variadic(db)
                            && pack.paramspec_attr(db).is_none() =>
                    {
                        Type::TypeVar(pack.with_paramspec_attr(db, ParamSpecAttrKind::Kwargs))
                    }
                    _ if is_whole => ty,
                    _ => KnownClass::Dict.to_specialized_instance(
                        db,
                        env,
                        &[KnownClass::Str.to_instance(db, env), ty],
                    ),
                });
            }
        }
    }
    arguments.push_keywords(keywords);
    // last, so that it is not taken to pass one of the keywords before it
    if let Some(ty) = keyword_variadic {
        arguments.push(Argument::Keywords, ty);
    }
}

/// Whether `ty` mentions a dynamic type anywhere but in the bound of a type variable.
///
/// The bound of `P.kwargs` is a mapping of any values, which doesn't make `P.kwargs` gradual.
pub(super) fn mentions_dynamic_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> bool {
    struct MentionsDynamicType<'a, 'db> {
        env: &'a ProgramEnvironment<'db>,
        found: Cell<bool>,
        recursion_guard: TypeCollector<'db>,
    }

    impl<'db> TypeVisitor<'db> for MentionsDynamicType<'_, 'db> {
        fn program_environment(&self) -> &ProgramEnvironment<'db> {
            self.env
        }

        fn should_visit_lazy_type_attributes(&self) -> bool {
            false
        }

        fn visit_type_var_type(&self, _db: &'db dyn Db, _typevar: TypeVarInstance<'db>) {}

        fn visit_type(&self, db: &'db dyn Db, ty: Type<'db>) {
            if ty.is_dynamic() {
                self.found.set(true);
            }
            if !self.found.get() {
                walk_type_with_recursion_guard(db, ty, self, &self.recursion_guard);
            }
        }
    }

    let visitor = MentionsDynamicType {
        env,
        found: Cell::new(false),
        recursion_guard: TypeCollector::default(),
    };
    visitor.visit_type(db, ty);
    visitor.found.get()
}

impl DeferredOperation {
    /// Whether this is a [`DeferredOperation::Call`].
    pub(crate) const fn is_call(&self) -> bool {
        matches!(self, DeferredOperation::Call(_))
    }

    /// basedpython: whether [`LinearForm`] takes this operation apart rather than treating
    /// it as an atom — which is also what makes it worth building at the value level.
    ///
    /// Flattening decides when two integer expressions name the same value, which covers
    /// `+`, `-`, `*` and the unary operators.
    pub(crate) const fn is_checked_arithmetic(&self) -> bool {
        matches!(
            self,
            DeferredOperation::Binary(
                ast::Operator::Add | ast::Operator::Sub | ast::Operator::Mult
            ) | DeferredOperation::Unary(
                ast::UnaryOp::USub | ast::UnaryOp::UAdd | ast::UnaryOp::Invert
            )
        )
    }

    /// basedpython: whether a body written against this operation is checked against the
    /// operation itself rather than against its reduced form.
    ///
    /// An arithmetic operation is decided by flattening; a call is decided by standing for
    /// itself, so the only source that names the same value is the very same call. The
    /// remaining kinds are deliberately weaker: an attribute type is *defined* to read as
    /// the bound's member before specialization, a `type def` reduces to its declared return
    /// type — the annotation its author wrote to make it checkable — and a match type
    /// reduces to a gradual type because which case applies is the whole question.
    const fn is_checked(&self) -> bool {
        self.is_checked_arithmetic() || self.is_call()
    }

    /// The operands that decide whether the operation can be evaluated yet.
    ///
    /// For most kinds that is every operand. A [`DeferredOperation::MatchType`] carries the
    /// match type itself as its first operand, which is not something a specialization
    /// substitutes and must not keep the operation symbolic on its own.
    fn deferring_operands<'a, 'db>(&self, operands: &'a [Type<'db>]) -> &'a [Type<'db>] {
        match self {
            DeferredOperation::MatchType => operands.get(1..).unwrap_or_default(),
            _ => operands,
        }
    }
}

/// An operation kept symbolic until a specialization substitutes the type parameters among its
/// `operands`.
///
/// `promotable` is the flag a literal carries: whether the operation is the value of an
/// expression, which a new list widens to the type it reduces to as it widens `1` to `int`, or a
/// type somebody wrote, `-> I + 1`, which stays as written. only the outermost operation carries
/// it, so the operands of two operations that differ only in it are the same types
#[salsa::interned(debug, heap_size = ruff_memory_usage::heap_size)]
pub struct DeferredType<'db> {
    #[returns(ref)]
    pub(crate) operation: DeferredOperation,
    #[returns(deref)]
    pub(crate) operands: Box<[Type<'db>]>,
    pub(crate) promotable: bool,
}

// The Salsa heap is tracked separately.
impl get_size2::GetSize for DeferredType<'_> {}

pub(super) fn walk_deferred_type<'db, V: visitor::TypeVisitor<'db> + ?Sized>(
    db: &'db dyn Db,
    deferred: DeferredType<'db>,
    visitor: &V,
) {
    for operand in deferred.operands(db) {
        visitor.visit_type(db, *operand);
    }
}

#[salsa::tracked]
impl<'db> DeferredType<'db> {
    /// Build the type of an operation in a type expression.
    ///
    /// Fully concrete operands are folded immediately (`1 + 1` → `Literal[2]`). If any
    /// operand still mentions a type parameter, the operation is kept symbolic so it
    /// can be re-evaluated on specialization. Otherwise it reduces to the ordinary
    /// (non-literal) result (`int + Literal[1]` → `int`).
    pub(crate) fn build(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        operation: &DeferredOperation,
        mut operands: Box<[Type<'db>]>,
    ) -> Type<'db> {
        // an operation stands for its operands' values, and whether a literal may be promoted
        // is not part of its value: a body's `s.startswith("foo")` is the call its annotation writes
        for operand in &mut operands {
            match operand {
                Type::LiteralValue(literal) => *literal = literal.to_unpromotable(),
                Type::Deferred(deferred) => *deferred = deferred.to_unpromotable(db),
                _ => {}
            }
        }
        if operation
            .deferring_operands(&operands)
            .iter()
            .any(|operand| operand_is_symbolic(db, env, *operand))
        {
            // an operation nested deeper than anything a type expression could spell is not a
            // relationship anybody wrote down: it is a value a loop is accumulating, one layer
            // per turn round the loop, and a union of those has no fixed point. past the limit
            // the operation stands for the type it already reads as everywhere but under
            // type-mapping, which is what makes the accumulation stop
            //
            // an operand that mentions `Divergent`, the type a cycle starts its value from, is
            // such a value too, and can be nothing else: no type expression spells it. kept
            // symbolic it would carry the marker past the point where the cycle removes it,
            // `t = f(t)` reading as `F(0 | Divergent)`
            if operands.iter().any(|operand| {
                deferral_depth(db, *operand, DEFERRAL_DEPTH_LIMIT) >= DEFERRAL_DEPTH_LIMIT
                    || any_over_type(db, env, *operand, false, |ty| {
                        matches!(ty, Type::Divergent(_))
                    })
            }) {
                return reduce(db, env, operation, &operands);
            }
            return Type::Deferred(Self::new(db, operation.clone(), operands, false));
        }
        evaluate(db, env, operation, &operands).unwrap_or_else(Type::unknown)
    }

    /// Whether an operation over these operands must be deferred, i.e. some operand
    /// still mentions a type parameter.
    pub(crate) fn is_deferred(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        operands: &[Type<'db>],
    ) -> bool {
        operands
            .iter()
            .any(|operand| operand_is_symbolic(db, env, *operand))
    }

    /// The non-symbolic meaning of the operation: what the result type would be if
    /// each operand were replaced by its upper bound. `Dim + 1` (with `Dim: int`)
    /// reduces to `int`, a comparison reduces to `bool`. Every non-mapping operation
    /// delegates here, so a deferred operation is indistinguishable from its reduced
    /// form everywhere except under type-mapping.
    pub(crate) fn reduced(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Type<'db> {
        // an intersection holding the operation reduces it each time it is built, to see
        // whether the reduced form leaves it empty
        self.cached_reduced(db, env.program(db))
    }

    /// The reduced form of this operation, with a cycle of reductions through it solved as
    /// [`solve_cycle`] describes.
    #[salsa::tracked(
        returns(copy),
        cycle_initial=|_, id, _, _, _| Type::divergent(id),
        cycle_fn=|db, cycle, previous: &Type<'db>, result: Type<'db>, _, program| {
            widened_cycle_value(db, &ProgramEnvironment::from_program(program), result, *previous, cycle)
        },
        heap_size=ruff_memory_usage::heap_size
    )]
    fn cached_reduced(self, db: &'db dyn Db, program: Program<'db>) -> Type<'db> {
        let itself = self.to_unpromotable(db);
        let component = itself.reduction_cycle(db, program);
        if !component.contains(&itself) {
            return itself.raw_reduced(db, program);
        }
        // every operation on the cycle solves the same equations, so they are solved once, under
        // the member with the lowest id. a member re-entered while the solution is being computed
        // finds none for it yet, and solves the equations itself
        let representative = component
            .iter()
            .copied()
            .min_by_key(AsId::as_id)
            .unwrap_or(itself);
        let lookup = |solution: &[(Self, Type<'db>)]| {
            solution
                .binary_search_by_key(&itself.as_id(), |(member, _)| member.as_id())
                .ok()
                .map(|position| solution[position].1)
        };
        let reduced = lookup(representative.solved_cycle(db, program))
            .or_else(|| lookup(&solve_cycle(db, program, &component)));
        match reduced {
            Some(reduced) if !reduced.is_never() => reduced,
            // a cycle that holds no value of its own gives its members none: `k` returning
            // nothing but `m`'s call and `m` nothing but `k`'s, or a return type annotated as
            // the call itself, `-> T.k(T)`. such a member reads as its own reduced form, the
            // cycle salsa marks `Divergent`, as it marks the return type of a method returning
            // its own call without a type parameter, rather than as `Never`, which would make
            // the code after it unreachable when an annotated one returns
            _ => self.cached_reduced(db, program),
        }
    }

    /// The reduced form of each operation on the cycle of reductions through this one, as
    /// [`solve_cycle`] gives it, in the order of the operations' ids.
    #[salsa::tracked(
        returns(ref),
        cycle_initial=|_, _, _, _, _| Box::default(),
        heap_size=ruff_memory_usage::heap_size
    )]
    fn solved_cycle(
        self,
        db: &'db dyn Db,
        program: Program<'db>,
    ) -> Box<[(DeferredType<'db>, Type<'db>)]> {
        solve_cycle(db, program, &self.reduction_cycle(db, program)).into_boxed_slice()
    }

    /// The reduced form of this operation as `reduce` gives it, before a cycle through the
    /// operation is cut.
    #[salsa::tracked(
        returns(copy),
        cycle_initial=|_, id, _, _, _| Type::divergent(id),
        cycle_fn=|db, cycle, previous: &Type<'db>, result: Type<'db>, _, program| {
            widened_cycle_value(db, &ProgramEnvironment::from_program(program), result, *previous, cycle)
        },
        heap_size=ruff_memory_usage::heap_size
    )]
    fn raw_reduced(self, db: &'db dyn Db, program: Program<'db>) -> Type<'db> {
        let env = &ProgramEnvironment::from_program(program);
        reduce(db, env, self.operation(db), self.operands(db))
    }

    /// The operations on a cycle of reductions through this one: those reached from it, by
    /// reducing an operation at the top of a reduced form again and again, from which it is
    /// reached in turn. this operation is one of them when it is on a cycle at all; otherwise
    /// the set is empty.
    ///
    /// a call through a type parameter reduces to the callee's return type, so two methods
    /// that return each other's call lead back to each other: `T.m(T)` reduces to `T.k(T)`,
    /// which reduces to `T.m(T)`. a method's call from a function nested in another method's
    /// body leads back the same way. the operations reachable from this one are visited once
    /// each, so a cycle that does not pass through this operation ends the search.
    fn reduction_cycle(self, db: &'db dyn Db, program: Program<'db>) -> FxHashSet<Self> {
        let mut reached_from: FxHashMap<Self, Vec<Self>> = FxHashMap::default();
        let mut visited = FxHashSet::default();
        let mut pending = vec![self];
        while let Some(operation) = pending.pop() {
            if !visited.insert(operation) {
                continue;
            }
            for_each_top_level_deferral(db, operation.raw_reduced(db, program), &mut |next| {
                let next = next.to_unpromotable(db);
                reached_from.entry(next).or_default().push(operation);
                pending.push(next);
            });
        }
        let mut leading_back = FxHashSet::default();
        let mut pending = vec![self];
        while let Some(operation) = pending.pop() {
            for &earlier in reached_from.get(&operation).into_iter().flatten() {
                if leading_back.insert(earlier) {
                    pending.push(earlier);
                }
            }
        }
        leading_back
    }

    /// Whether this is a call that passes every parameter of `pack`, `Fn(**P)`.
    pub(super) fn passes_parameters_of(
        self,
        db: &'db dyn Db,
        pack: BoundTypeVarInstance<'db>,
    ) -> bool {
        let DeferredOperation::Call(kinds) = self.operation(db) else {
            return false;
        };
        kinds
            .iter()
            .zip(self.operands(db).iter().skip(1))
            .any(|(kind, operand)| {
                matches!(kind, CallTypeArgument::Parameters)
                    && matches!(operand, Type::TypeVar(typevar) if typevar.is_same_typevar_as(db, pack))
            })
    }

    /// What this call returns when its callee no longer waits for a specialization, or the call
    /// itself. Arguments that mention the type parameters of the function making the call don't
    /// keep it from being answered there.
    pub(super) fn answered_by_known_callee(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Type<'db> {
        match self.operands(db) {
            [callee, ..] if !operand_is_symbolic(db, env, *callee) => self.reduced(db, env),
            _ => Type::Deferred(self),
        }
    }

    /// Map the operands and evaluate the operation again.
    ///
    /// `selected` is a parameter pack and the one of its parameter lists to call with. A wrapper
    /// of an overloaded function has an overload for each parameter list, and `Fn(**P)` as the
    /// return type of one of them is the result of a call with that list alone.
    pub(crate) fn apply_type_mapping_impl(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        type_mapping: &TypeMapping<'_, 'db>,
        tcx: TypeContext<'db>,
        visitor: &ApplyTypeMappingVisitor<'_, 'db>,
        selected: Option<(BoundTypeVarInstance<'db>, Type<'db>)>,
    ) -> Type<'db> {
        let map = |ty: Type<'db>| ty.apply_type_mapping_impl(db, env, type_mapping, tcx, visitor);
        if let Some(mapped) = self.map_call_through_receiver(db, env, map) {
            return mapped;
        }
        let is_call = self.operation(db).is_call();
        let operands = self
            .operands(db)
            .iter()
            .enumerate()
            .map(|(position, operand)| {
                let is_callee = is_call && position == 0;
                // basedpython: a call's callee that is a method whose callable mentions no type
                // parameter of its own is the same callable bound to the mapped receiver: mapping
                // would change nothing in it but would still walk its signature, and the return
                // type there can hold this same call, `k` returning `t.m(t)` and `m` returning
                // `t.k(t)`. a callable that does mention one, a method of a class specialized
                // with a type parameter, is mapped
                if is_callee
                    && let Type::BoundMethod(method) = operand
                    && matches!(method.func(db).free_typevars(db, env).0, TypeVarSet::None)
                {
                    return Type::BoundMethod(method.map_receiver(db, map));
                }
                if let Some((pack, parameters)) = selected
                    && let Type::TypeVar(typevar) = operand
                    && typevar.is_same_typevar_as(db, pack)
                {
                    return parameters;
                }
                map(*operand)
            })
            .collect();
        self.re_evaluate(db, env, operands)
    }

    /// Re-evaluate the operation against operands to which a type-mapping has already
    /// been applied. Folds when the operands became concrete, stays symbolic while
    /// still unresolved.
    pub(crate) fn re_evaluate(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        operands: Box<[Type<'db>]>,
    ) -> Type<'db> {
        let built = Self::build(db, env, self.operation(db), operands);
        if *self.promotable(db) {
            built.into_promotable_deferred(db)
        } else {
            built
        }
    }

    /// basedpython: maps this call, made through a type parameter that `map` makes concrete,
    /// the way a call written in the method's body on the concrete receiver is mapped: the call
    /// is evaluated against the arguments as the method passes them, and `map` is then applied
    /// to its value.
    ///
    /// a call on a concrete receiver resolves the callee's return type once, in terms of the
    /// callee's own type parameters, and specializes it to the arguments of each call. a
    /// call through a type parameter has to wait for the receiver instead, and evaluated with
    /// the arguments a specialization gives, it can lead to a call with arguments that no
    /// call before it had. in
    ///
    /// ```by
    /// class A:
    ///     def k[T: A](self, t: T, u):
    ///         return t.m(t, [u])
    ///     def m[T: A](self, t: T, u):
    ///         return t.k(t, [u])
    /// ```
    ///
    /// `A().k(A(), 0)` would need `m` of `list[int]`, which would need `k` of
    /// `list[list[int]]`, and so on without end. evaluated against `[u]`, the call of `m` is
    /// the same call for every argument `k` is given, so the call of `k` that `m` leads back
    /// to is the call being evaluated: a cycle, which widens to a fixed point as a recursive
    /// call on a concrete receiver does.
    ///
    /// only a callee that may return a call, as [`may_return_a_call`] decides, is read this
    /// way, since only it can lead to another. any other callee is evaluated against the
    /// mapped arguments, so `s.startswith(p)` still folds once both `s` and `p` are literals.
    /// returns `None` for any other operation, and for a call whose receiver `map` leaves
    /// symbolic, which [`reduce_method_call`] reduces the same way.
    fn map_call_through_receiver(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        map: impl Fn(Type<'db>) -> Type<'db>,
    ) -> Option<Type<'db>> {
        let call = self.through_receiver(db, env, |typevar| {
            Some(map(Type::TypeVar(typevar))).filter(|value| !operand_is_symbolic(db, env, *value))
        })?;
        let mapped = map(call.evaluated_call(db, env.program(db)));
        Some(if *self.promotable(db) {
            mapped.into_promotable_deferred(db)
        } else {
            mapped
        })
    }

    /// This call with each type parameter of its receiver replaced by the type `value` gives
    /// for it, when its callee is a method that may return a call and `value` gives a type for
    /// each. see [`DeferredType::map_call_through_receiver`]
    fn through_receiver(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        value: impl Fn(BoundTypeVarInstance<'db>) -> Option<Type<'db>>,
    ) -> Option<Self> {
        if !self.operation(db).is_call() {
            return None;
        }
        let [Type::BoundMethod(method), arguments @ ..] = self.operands(db) else {
            return None;
        };
        if !may_return_a_call(db, env, method.function(db)?) {
            return None;
        }
        let receiver_typevars = match method.self_instance(db).free_typevars(db, env).0 {
            TypeVarSet::All => return None,
            typevars => typevars,
        };
        let values = receiver_typevars
            .iter(db)
            .map(|typevar| Some((typevar, value(typevar)?)))
            .collect::<Option<Vec<_>>>()?;
        if values.is_empty() {
            return None;
        }
        let substitute = |ty: Type<'db>| {
            values.iter().fold(ty, |ty, (typevar, value)| {
                ty.substitute_one_typevar(db, env, *typevar, *value, AliasPolicy::Preserve)
            })
        };
        // the callee is rebound rather than mapped, for the reason the `Type::Deferred` arm of
        // `apply_type_mapping_impl` gives: the return type in its signature holds a call
        let callee = if matches!(method.func(db).free_typevars(db, env).0, TypeVarSet::None) {
            Type::BoundMethod(method.map_receiver(db, substitute))
        } else {
            substitute(Type::BoundMethod(*method))
        };
        let operands: Box<[Type<'db>]> = std::iter::once(callee)
            .chain(arguments.iter().map(|argument| substitute(*argument)))
            .collect();
        Some(Self::new(db, self.operation(db).clone(), operands, false))
    }

    /// The value of a call whose receiver no longer mentions a type parameter, against
    /// arguments that still may. see [`DeferredType::map_call_through_receiver`]
    ///
    /// a cycle of such calls widens as [`widened_cycle_value`] describes
    #[salsa::tracked(
        returns(copy),
        cycle_initial=|_, id, _, _, _| Type::divergent(id),
        cycle_fn=|db, cycle, previous: &Type<'db>, result: Type<'db>, _, program| {
            widened_cycle_value(db, &ProgramEnvironment::from_program(program), result, *previous, cycle)
        },
        heap_size=ruff_memory_usage::heap_size
    )]
    fn evaluated_call(self, db: &'db dyn Db, program: Program<'db>) -> Type<'db> {
        let env = &ProgramEnvironment::from_program(program);
        evaluate(db, env, self.operation(db), self.operands(db)).unwrap_or_else(Type::unknown)
    }

    /// this operation as the value of an expression, which a new list widens. see
    /// [`DeferredType`]
    fn to_promotable(self, db: &'db dyn Db) -> Self {
        if *self.promotable(db) {
            self
        } else {
            Self::new(db, self.operation(db).clone(), self.operands(db), true)
        }
    }

    /// this operation as a type somebody wrote, which stays as it is
    fn to_unpromotable(self, db: &'db dyn Db) -> Self {
        if *self.promotable(db) {
            Self::new(db, self.operation(db).clone(), self.operands(db), false)
        } else {
            self
        }
    }

    /// basedpython: whether this deferral is an attribute type (`T.a`).
    pub(crate) fn is_attribute(self, db: &'db dyn Db) -> bool {
        matches!(self.operation(db), DeferredOperation::Attribute(_))
    }

    /// basedpython: see [`DeferredOperation::is_checked_arithmetic`].
    pub(crate) fn is_checked_arithmetic(self, db: &'db dyn Db) -> bool {
        self.operation(db).is_checked_arithmetic()
    }

    /// basedpython: see [`DeferredOperation::is_checked`].
    pub(crate) fn is_checked(self, db: &'db dyn Db) -> bool {
        if !self.operation(db).is_checked() {
            return false;
        }
        if self.operation(db).is_call() {
            return true;
        }
        // A tuple repetition, `(T, U) * int`, folds to a tuple type that still holds its type
        // parameters and names exactly the same values, so a body is checked against that fold.
        // An arithmetic operation over integers has no such fold — it collapses to `int` — which
        // is why it is checked against the operation itself.
        !self
            .operands(db)
            .iter()
            .any(|operand| operand.exact_tuple_instance_spec(db).is_some())
    }
}

/// basedpython: whether a value-level operand is one whose value a specialization decides.
///
/// Unlike [`DeferredType::is_deferred`] this looks only at the operand itself instead of
/// walking into it. An arithmetic operand is a scalar, so a type parameter buried inside one
/// — the `T` in `list[T]` — contributes no value to keep symbolic; staying shallow also keeps
/// this off the hot path of every `+` in a basedpython file.
pub(crate) const fn is_symbolic_operand(ty: Type<'_>) -> bool {
    matches!(ty, Type::TypeVar(_) | Type::Deferred(_))
}

/// basedpython: whether a value-level operand is an integer, and so has a [`LinearForm`] that
/// can be compared against a declared return type. A non-integer operand — `str`
/// concatenation, say — has no such form, so keeping its operation symbolic would buy a
/// weaker relation and nothing else.
pub(crate) fn is_integer_operand<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> bool {
    ty.reduce_deferred(db, env)
        .is_subtype_of(db, env, KnownClass::Int.to_instance(db, env))
}

/// basedpython: an integer expression over type parameters flattened to
/// `constant + Σ coefficient × atom`.
///
/// A symbolic return type names one specific value per specialization, so a body must be
/// checked against the operation itself rather than against its reduced form — otherwise
/// `-> I + 1` accepts every `int`, including `i`. Two expressions that name the same value
/// need not be the same tree, though: `1 + i` differs from `i + 1` only in operand order,
/// and two applications of `-> I + 1` build `(I + 1) + 1` where the author wrote `I + 2`.
/// Flattening decides those agreements without needing a canonical form, which would have
/// to rank types against each other and make the answer depend on that ranking.
///
/// Only the operations [`DeferredOperation::is_checked_arithmetic`] admits are taken apart.
/// Anything else — a call, an attribute type, a bare type parameter — is an *atom*: it
/// stands for itself and agrees only with an identical type.
#[derive(Debug)]
pub(crate) struct LinearForm<'db> {
    constant: i64,
    /// A zero coefficient is dropped rather than stored, so that two forms are equal exactly
    /// when they agree on every term.
    terms: FxOrderMap<Type<'db>, i64>,
}

impl PartialEq for LinearForm<'_> {
    /// Two forms are compared term by term rather than in the order the terms happen to have
    /// been collected, so `A + B` and `B + A` are the same form. The map's own `Eq` would
    /// answer by insertion order, which is an artefact of the expression's shape — the very
    /// thing flattening exists to look past.
    fn eq(&self, other: &Self) -> bool {
        self.constant == other.constant
            && self.terms.len() == other.terms.len()
            && self
                .terms
                .iter()
                .all(|(atom, coefficient)| other.terms.get(atom) == Some(coefficient))
    }
}

impl Eq for LinearForm<'_> {}

impl<'db> LinearForm<'db> {
    fn constant(constant: i64) -> Self {
        Self {
            constant,
            terms: FxOrderMap::default(),
        }
    }

    fn atom(ty: Type<'db>) -> Self {
        Self {
            constant: 0,
            terms: std::iter::once((ty, 1)).collect(),
        }
    }

    fn as_constant(&self) -> Option<i64> {
        self.terms.is_empty().then_some(self.constant)
    }

    fn add(mut self, other: Self) -> Option<Self> {
        self.constant = self.constant.checked_add(other.constant)?;
        for (atom, coefficient) in other.terms {
            let combined = self
                .terms
                .get(&atom)
                .copied()
                .unwrap_or_default()
                .checked_add(coefficient)?;
            if combined == 0 {
                self.terms.remove(&atom);
            } else {
                self.terms.insert(atom, combined);
            }
        }
        Some(self)
    }

    fn scale(mut self, factor: i64) -> Option<Self> {
        if factor == 0 {
            return Some(Self::constant(0));
        }
        self.constant = self.constant.checked_mul(factor)?;
        for coefficient in self.terms.values_mut() {
            *coefficient = coefficient.checked_mul(factor)?;
        }
        Some(self)
    }

    fn negate(self) -> Option<Self> {
        self.scale(-1)
    }

    /// Flatten `ty`. `None` means the question cannot be decided — the arithmetic overflowed
    /// — rather than that the type has no form; the caller must not read that as disagreement.
    fn of(db: &'db dyn Db, ty: Type<'db>) -> Option<Self> {
        if let Some(value) = ty
            .as_literal_value()
            .and_then(super::literal::LiteralValueType::as_int)
        {
            return Some(Self::constant(value));
        }

        let Type::Deferred(deferred) = ty else {
            return Some(Self::atom(ty));
        };
        // whether a list may widen an operation says nothing of the value it names, so a
        // body's `fn(a)` is the call its annotation writes
        let ty = Type::Deferred(deferred.to_unpromotable(db));
        if !deferred.is_checked_arithmetic(db) {
            return Some(Self::atom(ty));
        }

        match (deferred.operation(db), deferred.operands(db)) {
            (DeferredOperation::Binary(op), [left, right]) => {
                let left = Self::of(db, *left)?;
                let right = Self::of(db, *right)?;
                match op {
                    ast::Operator::Add => left.add(right),
                    ast::Operator::Sub => left.add(right.negate()?),
                    // a product of two unknowns is not linear, so it stands for itself
                    ast::Operator::Mult => match (left.as_constant(), right.as_constant()) {
                        (Some(factor), _) => right.scale(factor),
                        (_, Some(factor)) => left.scale(factor),
                        _ => Some(Self::atom(ty)),
                    },
                    _ => Some(Self::atom(ty)),
                }
            }
            (DeferredOperation::Unary(op), [operand]) => match op {
                ast::UnaryOp::USub => Self::of(db, *operand)?.negate(),
                ast::UnaryOp::UAdd => Self::of(db, *operand),
                // `~I` is `-I - 1`, but only for an integer, and the operand's bound is not
                // consulted here. leaving it whole costs nothing: it still agrees with itself
                _ => Some(Self::atom(ty)),
            },
            _ => Some(Self::atom(ty)),
        }
    }

    /// Whether `source` and `target` name the same value. `None` when undecidable, in which
    /// case the caller falls back to the reduced relation rather than inventing an answer.
    pub(crate) fn same_value(
        db: &'db dyn Db,
        source: Type<'db>,
        target: Type<'db>,
    ) -> Option<bool> {
        Some(Self::of(db, source)? == Self::of(db, target)?)
    }
}

impl<'db> Type<'db> {
    /// `self` as the value of an expression, when it is an operation kept symbolic: a new list
    /// widens it to the type it reduces to, as it widens a literal. any other type is returned
    /// unchanged
    #[must_use]
    pub(crate) fn into_promotable_deferred(self, db: &'db dyn Db) -> Type<'db> {
        match self {
            Type::Deferred(deferred) => Type::Deferred(deferred.to_promotable(db)),
            _ => self,
        }
    }

    /// `self` as the target of a source whose type parameters and deferred operations were
    /// replaced by what bounds them: the checked deferrals it is, or has among its union
    /// arms, are left out, and `None` when nothing is left. such a deferral accepts only a
    /// source that names its value, and a replaced source names none
    pub(crate) fn without_checked_deferrals(self, db: &'db dyn Db) -> Option<Type<'db>> {
        let is_checked =
            |ty: &Type<'db>| matches!(ty, Type::Deferred(deferred) if deferred.is_checked(db));
        match self {
            Type::Union(union) if union.elements(db).iter().any(is_checked) => {
                Some(union.filter(db, |arm| !is_checked(arm))).filter(|left| !left.is_never())
            }
            _ if is_checked(&self) => None,
            _ => Some(self),
        }
    }

    /// Collapse a top-level [`DeferredType`] to its reduced form; any other type is
    /// returned unchanged.
    #[must_use]
    pub fn reduce_deferred(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Type<'db> {
        match self {
            Type::Deferred(deferred) => deferred.reduced(db, env),
            _ => self,
        }
    }
}

/// The reduced form of each operation on a cycle of reductions, `component`, solved together.
///
/// a call through a type parameter reduces to the callee's return type, and every reader of a
/// reduced form reads through the operations at its top, so a reduced form holding an operation
/// on its own cycle would be read again without end: two methods returning each other's call,
/// `T.m(T)` reducing to `T.k(T)`, which reduces to `T.m(T)`. each operation's reduced form is an
/// equation over the others, and they are solved together as their least fixed point: every
/// reduced form starts as `Never`, and an operation is reduced again, with each member at its top
/// read as the value it has so far, until no value changes. a cycle where one method returns `1`
/// reduces to `1` throughout, and one that holds no value of its own leaves its members `Never`,
/// which [`DeferredType::cached_reduced`] reads as the cycle's `Divergent`. the solution doesn't
/// depend on which member is reduced first. a value is only ever a union or intersection of the
/// parts of the members' reduced forms that are not members, of which there are finitely many,
/// and it only grows, so the values stop changing.
///
/// an operation that is not on the cycle stays where `reduce` left it, since its reduced form can
/// still say something its bounds cannot: `T.b` reduces to `J + 1` for a `b: J + 1`.
fn solve_cycle<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
    component: &FxHashSet<DeferredType<'db>>,
) -> Vec<(DeferredType<'db>, Type<'db>)> {
    let env = &ProgramEnvironment::from_program(program);
    let mut members: Vec<DeferredType<'db>> = component.iter().copied().collect();
    members.sort_by_key(AsId::as_id);
    let index: FxHashMap<DeferredType<'db>, usize> = members
        .iter()
        .enumerate()
        .map(|(position, member)| (*member, position))
        .collect();
    let raw: Vec<Type<'db>> = members
        .iter()
        .map(|member| member.raw_reduced(db, program))
        .collect();
    let mut readers: Vec<Vec<usize>> = vec![Vec::new(); members.len()];
    for (reader, reduced) in raw.iter().enumerate() {
        for_each_top_level_deferral(db, *reduced, &mut |operation| {
            if let Some(&read) = index.get(&operation.to_unpromotable(db)) {
                readers[read].push(reader);
            }
        });
    }

    let mut values = vec![Type::Never; members.len()];
    let mut pending: Vec<usize> = (0..members.len()).rev().collect();
    let mut queued = vec![true; members.len()];
    while let Some(position) = pending.pop() {
        queued[position] = false;
        let value = substitute_top_level_deferrals(db, env, raw[position], &|operation| {
            index
                .get(&operation.to_unpromotable(db))
                .map(|&read| values[read])
        });
        if value != values[position] {
            values[position] = value;
            for &reader in &readers[position] {
                if !queued[reader] {
                    queued[reader] = true;
                    pending.push(reader);
                }
            }
        }
    }
    members.into_iter().zip(values).collect()
}

/// Whether a call of `function` may return another call, and so lead to one: a method whose
/// return type is read off its body, or one whose annotation names a call, `-> T.k(T)`.
///
/// a return type read off the body is not looked at: the call asking may be part of the cycle
/// that infers it, which reads it as `Divergent` until the cycle settles
fn may_return_a_call<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    function: FunctionType<'db>,
) -> bool {
    let is_call = |ty: Type<'db>| {
        let Type::Deferred(deferred) = ty else {
            return false;
        };
        deferred.operation(db).is_call()
    };
    !function.has_explicit_return_annotation(db)
        || function
            .signature(db)
            .iter()
            .any(|signature| any_over_type(db, env, signature.return_ty, false, is_call))
}

/// The reduced form of a call through a type parameter of a method that may return a call:
/// the method's return type with the calls at its top reduced, [`reduced_return_type`],
/// specialized to the call's arguments as a call of the method is.
///
/// the calls a method's return type holds are written in terms of its own parameters, so they
/// are reduced once for the method rather than once for each call of it. reducing them after
/// specializing them to each call's arguments could lead to ever larger arguments: `k`
/// returning `t.m(t, [u])` and `m` returning `t.k(t, [u])` would reduce `T.k(T, 0)` to
/// `T.m(T, list[0])`, and that to `T.k(T, list[list[0]])`, without end. reduced for the
/// methods, `k`'s call of `m` leads back to the reduced return type of `k`: a cycle, which
/// widens as [`widened_cycle_value`] describes.
///
/// `None` for a callee that is not such a method, or a receiver that is not symbolic, whose
/// call is evaluated instead (see [`DeferredType::map_call_through_receiver`]).
fn reduce_method_call<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    kinds: &[CallTypeArgument],
    operands: &[Type<'db>],
) -> Option<Type<'db>> {
    let [Type::BoundMethod(method), arguments @ ..] = operands else {
        return None;
    };
    if !operand_is_symbolic(db, env, method.self_instance(db)) {
        return None;
    }
    let function = method.function(db)?;
    if !may_return_a_call(db, env, function) {
        return None;
    }
    let [signature] = function.signature(db).overloads.as_slice() else {
        return None;
    };
    let signature = CallableSignature::single(
        signature
            .clone()
            .with_return_type(reduced_return_type(db, function)),
    )
    .bind_method_receiver(
        db,
        env,
        method.signature_receiver(db),
        method.typing_self_type(db),
    );
    let callee = Type::Callable(CallableType::new(db, signature, CallableTypeKind::Regular));
    Some(try_call_type(db, env, callee, kinds, arguments).unwrap_or_else(Type::unknown))
}

/// The return type of `function`, a method that may return a call, with each call at its top
/// reduced, or `Unknown` for an overloaded method, which has no single return type. see
/// [`reduce_method_call`]
#[salsa::tracked(
    returns(copy),
    cycle_initial = |_, id, _, _| Type::divergent(id),
    cycle_fn = |db, cycle, previous: &Type<'db>, result: Type<'db>, function: FunctionType<'db>| {
        let env = &ProgramEnvironment::from_scope(function.literal(db).last_definition.body_scope(db));
        widened_cycle_value(db, env, result, *previous, cycle)
    },
    heap_size = ruff_memory_usage::heap_size,
)]
fn reduced_return_type<'db>(db: &'db dyn Db, function: FunctionType<'db>) -> Type<'db> {
    // the return type is read where the function is defined, so it is reduced in that file's
    // environment rather than in the environment of any one call
    let env = &ProgramEnvironment::from_scope(function.literal(db).last_definition.body_scope(db));
    let [signature] = function.signature(db).overloads.as_slice() else {
        return Type::unknown();
    };
    // only the calls are reduced: an operation of another kind leads to no call, and left as it
    // is it folds against the call's arguments, `u + 1` reading as `6` for `5`
    substitute_top_level_deferrals(db, env, signature.return_ty, &|operation| {
        operation
            .operation(db)
            .is_call()
            .then(|| operation.reduced(db, env))
    })
}

/// A round of a fixed-point iteration over the value of deferred operations that lead to one
/// another, widened so that the iteration reaches its fixed point.
///
/// the operations are the calls the methods' bodies make, read in terms of the methods'
/// parameters, and the operations those calls lead to. their values can nest as a cycle of
/// return types read off bodies can: `k` returning `u` or `m` of `[u]`, and `m` returning `u` or
/// `k` of `[u]`, is `u`, `list[u]`, `list[list[u]]` and so on without end. each arm of a round's
/// value that nests deeper than such a return type may, [`RETURN_TYPE_NESTING_LIMIT`], is given
/// up as `Unknown`: what the operations return past that depth is not known, and a type that
/// left it out would claim they never return it.
///
/// the arms are widened one at a time, so an arm is kept or given up by its own depth alone: a
/// round with one deep arm keeps the shallower ones, rather than collapsing to `Unknown` and
/// leaving the value to whichever round got that deep first
fn widened_cycle_value<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    result: Type<'db>,
    previous: Type<'db>,
    cycle: &salsa::Cycle,
) -> Type<'db> {
    let widen = |arm: Type<'db>| {
        let (depth, _) = max_constructor_and_typevar_depth(db, env, arm);
        if depth < RETURN_TYPE_NESTING_LIMIT {
            arm
        } else {
            Type::unknown()
        }
    };
    let result = match result {
        Type::Union(union) => union.map(db, env, |arm| widen(*arm)),
        _ => widen(result),
    };
    result.cycle_normalized(db, env, previous, cycle)
}

/// Replace each deferred operation at the top of `ty`, in the places
/// [`for_each_top_level_deferral`] visits, with the type `value` gives for it, keeping each one
/// it gives none for.
fn substitute_top_level_deferrals<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
    value: &impl Fn(DeferredType<'db>) -> Option<Type<'db>>,
) -> Type<'db> {
    match ty {
        Type::Deferred(operation) => value(operation).unwrap_or(ty),
        Type::Union(union) => union.map(db, env, |arm| {
            substitute_top_level_deferrals(db, env, *arm, value)
        }),
        Type::Intersection(intersection) => intersection.map_positive(db, env, |positive| {
            substitute_top_level_deferrals(db, env, *positive, value)
        }),
        _ => ty,
    }
}

/// Call `f` on each deferred operation at the top of `ty`: `ty` itself, the arms of a union, and
/// the positive elements of an intersection, through any nesting of the two.
fn for_each_top_level_deferral<'db>(
    db: &'db dyn Db,
    ty: Type<'db>,
    f: &mut impl FnMut(DeferredType<'db>),
) {
    match ty {
        Type::Deferred(deferred) => f(deferred),
        Type::Union(union) => {
            for arm in union.elements(db) {
                for_each_top_level_deferral(db, *arm, f);
            }
        }
        Type::Intersection(intersection) => {
            for positive in intersection.positive(db) {
                for_each_top_level_deferral(db, *positive, f);
            }
        }
        _ => {}
    }
}

/// How deeply deferred operations nest inside one another in `ty`, saturating at `limit`.
///
/// a union counts as deep as its deepest element, and an intersection as its deepest positive
/// one. a loop accumulating `t = t + f(i)` gives `t` the type `0 | 0 + F(int)` on its second
/// turn, so each layer the loop adds sits inside the union of the value the loop started from
/// and the one it has built so far, and `while t: t = f(t)` narrows that union as well
fn deferral_depth<'db>(db: &'db dyn Db, ty: Type<'db>, limit: usize) -> usize {
    let deepest = |elements: &[Type<'db>]| {
        elements
            .iter()
            .map(|element| deferral_depth(db, *element, limit))
            .max()
            .unwrap_or(0)
    };
    let deferred = match ty {
        Type::Deferred(deferred) => deferred,
        Type::Union(union) => return deepest(union.elements(db)),
        Type::Intersection(intersection) => {
            return deepest(
                &intersection
                    .positive(db)
                    .iter()
                    .copied()
                    .collect::<Vec<_>>(),
            );
        }
        _ => return 0,
    };
    if limit <= 1 {
        return 1;
    }
    1 + deferred
        .operands(db)
        .iter()
        .map(|operand| deferral_depth(db, *operand, limit - 1))
        .max()
        .unwrap_or(0)
}

/// The deepest an operation may nest and still be worth keeping symbolic.
///
/// Hand-written type-level arithmetic is one or two operations deep — `Array[Dim + 1]`,
/// `Array[Dim * 2 + 1]`. Anything far past that was built a layer at a time by inference
/// rather than written by anybody.
const DEFERRAL_DEPTH_LIMIT: usize = 8;

/// The non-symbolic meaning of an operation over `operands`: what the result would be if
/// each operand were replaced by its upper bound.
fn reduce<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    operation: &DeferredOperation,
    operands: &[Type<'db>],
) -> Type<'db> {
    // a `type def` cannot be reduced by substituting bounds: running the body is
    // the only way to learn its result, and running it against a bound would
    // answer a question nobody asked. its declared return type is the reduced
    // form, which is why annotating a type function is what makes generic code
    // using it checkable
    // a match type has no bound to substitute either: every case body is a different
    // type, and picking one is the whole question. an unresolved application is gradual
    if matches!(operation, DeferredOperation::MatchType) {
        return Type::unknown();
    }

    if matches!(operation, DeferredOperation::TypeFn) {
        let [Type::FunctionLiteral(function), arguments @ ..] = operands else {
            return Type::unknown();
        };
        return unevaluated_type(db, *function, arguments);
    }

    let operands: Box<[Type<'db>]> = operands
        .iter()
        .map(|operand| operand.reduce_deferred(db, env))
        .collect();

    if let DeferredOperation::Call(kinds) = operation
        && let Some(reduced) = reduce_method_call(db, env, kinds, &operands)
    {
        return reduced;
    }

    // an attribute type is the one operation whose receiver has to be substituted rather
    // than merely reduced: looking the member up on the type parameter itself is what
    // *produces* this very deferral for a structural bound, so the reduction would answer
    // with the question. the bound is what the parameter stands for before specialization
    if let DeferredOperation::Attribute(name) = operation {
        let [receiver] = &*operands else {
            return Type::unknown();
        };
        let receiver = match receiver.as_typevar() {
            Some(bound_typevar) => bound_typevar
                .require_bound_or_constraints(db, env)
                .as_type(db, env),
            None => *receiver,
        };
        return receiver
            .member(db, env, name)
            .ignore_possibly_undefined()
            .unwrap_or_else(Type::unknown);
    }

    evaluate(db, env, operation, &operands).unwrap_or_else(Type::unknown)
}

/// Evaluate a deferred operation against operands that no longer mention a type
/// parameter, reusing value inference's fold. Returns `None` only when the operation
/// is genuinely unsupported between the operands.
fn evaluate<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    operation: &DeferredOperation,
    operands: &[Type<'db>],
) -> Option<Type<'db>> {
    match *operation {
        DeferredOperation::Binary(op) => {
            let [left, right] = operands else { return None };
            // a deferred fold has no expression to hang a deprecation diagnostic on, so
            // whatever the dunder fallback records here is discarded
            literal_binary_op(
                db,
                env,
                *left,
                *right,
                op,
                LiteralFolding::BASEDPYTHON,
                &mut BinaryInferenceState::default(),
            )
            // the same tuple folds the value inferrer applies: without them
            // `(X,) * Dim` would re-evaluate through typeshed's `tuple.__mul__` and
            // widen to `tuple[X, ...]`, throwing away the length the fold just learned
            .or_else(|| match op {
                ast::Operator::Mult => fold_tuple_multiplication(db, env, *left, *right),
                ast::Operator::Add => {
                    fold_tuple_concat(db, env, GradualReading::Explicit, *left, *right)
                }
                _ => None,
            })
            .or_else(|| {
                Type::try_call_bin_op_result(db, env, *left, op, *right)
                    .map(|result| result.return_type)
            })
        }
        DeferredOperation::Attribute(ref name) => {
            let [receiver] = operands else { return None };
            receiver.member(db, env, name).ignore_possibly_undefined()
        }
        DeferredOperation::Unary(op) => {
            let [operand] = operands else { return None };
            if let Type::LiteralValue(literal) = operand
                && let Some(folded) = literal_unary_op(db, env, op, *literal)
            {
                return Some(folded);
            }
            let dunder = match op {
                ast::UnaryOp::USub => "__neg__",
                ast::UnaryOp::UAdd => "__pos__",
                ast::UnaryOp::Invert => "__invert__",
                _ => return None,
            };
            operand
                .try_call_dunder(
                    db,
                    env,
                    dunder,
                    CallArguments::none(),
                    TypeContext::default(),
                )
                .ok()
                .map(|bindings| bindings.return_type(db, env))
        }
        DeferredOperation::Call(ref kinds) => {
            let [callee, args @ ..] = operands else {
                return None;
            };
            // re-resolve a bound method against its (now possibly concrete) receiver,
            // so a known literal-folding method — `str.startswith`, ... — re-folds once
            // the receiver is a literal. member lookup on `Literal["ab"]` yields the
            // folding `KnownBoundMethod`, whereas the stored method was bound to the
            // still-abstract type parameter
            let callee = match callee {
                Type::BoundMethod(method) if let Some(function) = method.function(db) => method
                    .self_instance(db)
                    .member(db, env, function.name(db))
                    .ignore_possibly_undefined()
                    .unwrap_or(*callee),
                _ => *callee,
            };
            try_call_type(db, env, callee, kinds, args)
        }
        DeferredOperation::TypeFn => {
            let [Type::FunctionLiteral(function), arguments @ ..] = operands else {
                return None;
            };
            let arguments = TypeFnArguments::new(db, arguments.to_vec().into_boxed_slice());
            match evaluate_type_fn(db, *function, arguments) {
                TypeFnOutcome::Type(ty) => Some(*ty),
                // a re-evaluated application has no diagnostic sink — the error was
                // either already reported at a ground application site or belongs to a
                // specialization that cannot host a diagnostic. degrade to the
                // declared return rather than reporting nothing and inferring a type
                TypeFnOutcome::TypeError(_)
                | TypeFnOutcome::Failed(_)
                | TypeFnOutcome::Refused(_) => None,
            }
        }
        DeferredOperation::MatchType => {
            let [
                Type::KnownInstance(KnownInstanceType::TypeAliasType(alias)),
                arguments @ ..,
            ] = operands
            else {
                return None;
            };
            let alias = alias.as_pep_695_type_alias()?;
            let specialized = alias.apply_specialization(db, |generic_context| {
                generic_context.specialize(db, arguments.to_vec())
            });
            match evaluate_match_type(db, specialized)? {
                MatchTypeOutcome::Matched(ty) => Some(*ty),
                // a specialization that decides no case has no value; `Unknown` keeps it
                // gradual rather than inventing one. the mismatch is reported where the
                // application is written
                MatchTypeOutcome::Unresolved
                | MatchTypeOutcome::NoCaseMatched
                | MatchTypeOutcome::TooLarge => None,
            }
        }
        DeferredOperation::Compare(op) => {
            let [left, right] = operands else { return None };
            // rich comparisons fold to a `Literal[bool]` for literal operands and to
            // `bool` otherwise; identity/membership operators fall back to `bool`
            Some(
                deferred_comparison(db, env, *left, op, *right)
                    .unwrap_or_else(|| KnownClass::Bool.to_instance(db, env)),
            )
        }
    }
}

/// Whether `ty` still mentions a free type parameter, meaning an operation over it cannot be
/// evaluated yet. a nested operation that mentions one makes `ty` mention it too.
///
/// A type parameter the operand binds itself is not one a specialization substitutes: the
/// `T` of a generic function `choose[T]` is solved by calling it, so the call `choose(None,
/// B)` waits for `B` alone.
fn operand_is_symbolic<'db>(db: &'db dyn Db, env: &ProgramEnvironment<'db>, ty: Type<'db>) -> bool {
    !matches!(ty.free_typevars(db, env).0, TypeVarSet::None)
}
