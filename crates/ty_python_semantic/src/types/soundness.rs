//! runtime soundness-check queries for the basedpython transpiler
//!
//! the transpiler inserts `_soundness_check(expr, target)` validations at
//! expressions whose inferred type rests on an assumption ty cannot verify:
//! a typevar solution at a generic call site, an annotated container's
//! element projection, or an explicit `Any` flowing into a declared binding.
//! these queries answer the two questions that decide an insertion:
//!
//! - does this expression's type rest on such an assumption? (the gates:
//!   `call_result_is_typevar_derived`, `is_specialized_generic_instance`)
//! - can the inferred type be validated with `isinstance` at runtime, and
//!   what second argument does that check take? (`runtime_check_target`)

use ruff_db::files::File;

use crate::Db;
use crate::place::{Place, explicit_global_symbol};
use crate::types::ProgramEnvironment;
use crate::types::instance::Protocol;
use crate::types::literal::LiteralValueTypeKind;
use crate::types::reified_infer::{
    ArgVariance, parametric_soundness_spelling, protocol_structural_members,
};
use crate::types::runtime_spelling::{RuntimeSite, RuntimeSpelling, SpellingHelper};
use crate::types::signatures::CallableSignature;
use crate::types::visitor::any_over_type;
use crate::types::{ClassLiteral, ClassType, FunctionType, KnownClass, Type};
use ty_module_resolver::{KnownModule, file_to_module};
use ty_python_core::semantic_index;

/// The second argument of a shallow `isinstance` soundness check.
///
/// structured rather than spelled, because the transpiler writes it as python source
/// while the native backend resolves each class and tests against it directly.
/// [`Self::spelling`] is how it is written out
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckTarget {
    /// a class, by the name module scope reaches it through: a binding of the
    /// module's own, or a builtin the module leaves unbound
    Class(RuntimeSpelling),
    /// `type(None)`
    NoneType,
    /// a value the checker reads as a class, which holds a class or a specialization of one:
    /// `[list[int]][0]` is a `type[list[int]]` to the checker, and a `types.GenericAlias`, which
    /// no `isinstance(_, type)` admits, to python
    ClassValue,
    /// a range, `LiteralRange[start, stop]`: the exact ints from `start` up to `stop`, where
    /// `None` is an open end. python has no class for one, and the runtime makes a class whose
    /// `isinstance` is `type(v) is int` and the two comparisons, so a `bool` or an instance of an
    /// `int` subclass is not one, as it is not to the checker
    IntRange {
        start: Option<i64>,
        /// one past the last value, which for a range ending at `i64::MAX` is past `i64`
        stop: Option<i128>,
    },
    /// any one of several, which `isinstance` accepts as a tuple
    AnyOf(Vec<CheckTarget>),
}

impl CheckTarget {
    /// the second argument of the `isinstance` call
    pub fn spelling(&self) -> RuntimeSpelling {
        match self {
            Self::Class(name) => name.clone(),
            Self::NoneType => RuntimeSpelling::text("type(None)"),
            Self::ClassValue => RuntimeSpelling::helper(SpellingHelper::ClassValue),
            Self::IntRange { start, stop } => {
                let end = |end: Option<String>| end.unwrap_or_else(|| "None".to_owned());
                let mut spelling = RuntimeSpelling::helper(SpellingHelper::IntRange);
                spelling.push_str(&format!(
                    "({}, {})",
                    end(start.map(|start| start.to_string())),
                    end(stop.map(|stop| stop.to_string())),
                ));
                spelling
            }
            Self::AnyOf(parts) => {
                let mut spelling = RuntimeSpelling::text("(");
                spelling.push(&RuntimeSpelling::join(
                    parts.iter().map(Self::spelling),
                    ", ",
                ));
                spelling.push_str(")");
                spelling
            }
        }
    }
}

impl CheckKind {
    /// the spelling the check writes its target with
    pub(crate) fn spelling(&self) -> RuntimeSpelling {
        match self {
            Self::Isinstance(target) => target.spelling(),
            Self::Parametric { alias, .. } => alias.clone(),
        }
    }
}

impl CastCheck {
    /// the spelling the check writes its target with, when it writes one
    pub(crate) fn spelling(&self) -> Option<RuntimeSpelling> {
        match self {
            Self::Kind(kind) => Some(kind.spelling()),
            Self::Protocol | Self::Unchecked | Self::Members(_) => None,
        }
    }
}

/// How a runtime soundness check validates a value against a target type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckKind {
    /// a shallow `isinstance(value, <target>)` check (`str`, `(int, type(None))`)
    Isinstance(CheckTarget),
    /// a deep check that validates the base class *and*, when the value
    /// carries `__orig_class__`, its type arguments. `alias` is the runtime
    /// spelling of the specialization (`A[int]`); `variances` is one code per
    /// type parameter (0 invariant, 1 covariant, 2 contravariant, 3 bivariant)
    Parametric {
        alias: RuntimeSpelling,
        variances: Vec<u8>,
    },
}

/// How a checked `cast` / `cast?` validates its value against the target type.
///
/// A superset of [`CheckKind`]: a cast target may be a *protocol*, which a
/// general soundness check simply skips but a cast must handle without emitting
/// a runtime `isinstance` against a subscripted (or non-`@runtime_checkable`)
/// protocol — which would raise `TypeError` at runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CastCheck {
    /// a shallow or deep soundness check, exactly as a soundness insertion uses
    Kind(CheckKind),
    /// basedpython: a protocol target the structural check can validate against
    /// the value's reified annotations. the member list itself comes from the
    /// shared parametric engine at lowering time, so this only records *that*
    /// the target is checkable
    Protocol,
    /// a protocol target with no faithful runtime check — a member whose
    /// specialized type has no runtime spelling (a callable attribute). no sound
    /// residue exists, so the checked cast degrades to an unchecked
    /// `typing.cast` rather than a crashing `isinstance`
    Unchecked,
    /// basedpython: a `Literal` target, checked by *membership*. a `Literal` is
    /// a set of values rather than a class, so `isinstance` cannot test one at
    /// all (`isinstance(v, Literal["a"])` raises), and promoting it to the
    /// values' class would accept every other value of that class
    Members(LiteralMembers),
}

/// basedpython: the values a `Literal` or `LiteralRange` target admits, as a checked cast tests
/// them
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiteralMembers {
    /// the python spellings of the single values, tested with `in`
    pub values: Vec<String>,
    /// the inclusive ends of each range, tested with `type(v) is int and lower <= v <= upper`,
    /// where an open end is left out
    pub int_ranges: Vec<(Option<i64>, Option<i64>)>,
}

/// basedpython: the values a `Literal` or `LiteralRange` target admits, when every arm
/// of `ty` is a literal whose value has a spelling or a range.
///
/// An enum member is deliberately excluded: its spelling depends on the enum's
/// name being bound in the emitting module, which the shallow `isinstance`
/// against the enum class already covers.
fn literal_members<'db>(db: &'db dyn Db, ty: Type<'db>) -> Option<LiteralMembers> {
    fn collect<'db>(db: &'db dyn Db, ty: Type<'db>, out: &mut LiteralMembers) -> bool {
        match ty {
            Type::TypeAlias(alias) => collect(db, alias.value_type(db), out),
            Type::Union(union) => union
                .elements(db)
                .iter()
                .all(|element| collect(db, *element, out)),
            _ if ty.is_none(db) => {
                out.values.push("None".to_owned());
                true
            }
            Type::LiteralValue(literal) => match literal.kind() {
                LiteralValueTypeKind::Bool(value) => {
                    out.values
                        .push(if value { "True" } else { "False" }.to_owned());
                    true
                }
                LiteralValueTypeKind::Int(value) => {
                    out.values.push(value.as_i64().to_string());
                    true
                }
                // a range holds exact ints, which no `in` over spelled values can test without
                // also admitting `True` for `1`
                LiteralValueTypeKind::IntRange(range) => {
                    let interval = range.interval(db);
                    out.int_ranges.push((interval.lower(), interval.upper()));
                    true
                }
                LiteralValueTypeKind::String(value) => {
                    out.values.push(python_string_literal(value.value(db)));
                    true
                }
                // a bytes literal only has a faithful spelling when every byte
                // is ascii; anything else would need an escape table this does
                // not carry, and falls back to the ordinary plan
                LiteralValueTypeKind::Bytes(value) => match str::from_utf8(value.value(db)) {
                    Ok(text) if text.is_ascii() => {
                        out.values.push(format!("b{}", python_string_literal(text)));
                        true
                    }
                    _ => false,
                },
                LiteralValueTypeKind::Enum(_)
                | LiteralValueTypeKind::LiteralString
                | LiteralValueTypeKind::Float(_)
                | LiteralValueTypeKind::Complex(_)
                | LiteralValueTypeKind::Template(_) => false,
            },
            _ => false,
        }
    }

    let mut members = LiteralMembers {
        values: Vec::new(),
        int_ranges: Vec::new(),
    };
    (collect(db, ty, &mut members) && !(members.values.is_empty() && members.int_ranges.is_empty()))
        .then_some(members)
}

/// a python string literal spelling `value`, double-quoted, with the characters
/// python needs escaped escaped
fn python_string_literal(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

/// The runtime check a checked `cast` / `cast?` applies to validate its value
/// against target type `ty`.
///
/// Unlike a general soundness check, a protocol target is not skipped: a
/// data-member protocol is checked structurally ([`CastCheck::Protocol`]) and a
/// protocol with no faithful check degrades to [`CastCheck::Unchecked`]. This
/// keeps the emitted code from ever running `isinstance` against a subscripted
/// or non-`@runtime_checkable` protocol, which raises at runtime.
///
/// `site` is the cast's written target, where the check runs: a check whose target reads a
/// name that does not hold there the binding the checker resolved has no plan
pub(crate) fn cast_check_plan<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    ty: Type<'db>,
    site: Option<RuntimeSite<'db>>,
) -> Option<CastCheck> {
    let plan = cast_check_plan_anywhere(db, env, file, ty)?;
    if let Some(site) = site
        && plan
            .spelling()
            .is_some_and(|spelling| spelling.unbound_read(db, env, site).is_some())
    {
        return None;
    }
    Some(plan)
}

fn cast_check_plan_anywhere<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    ty: Type<'db>,
) -> Option<CastCheck> {
    if let Type::ProtocolInstance(instance) = ty {
        if let Protocol::FromClass(protocol_class) = instance.inner
            && protocol_structural_members(db, env, file, *protocol_class).is_some()
        {
            return Some(CastCheck::Protocol);
        }
        // a protocol with a method member, an unspellable data member, or a
        // synthesized structural protocol has no annotation to check against
        return Some(CastCheck::Unchecked);
    }
    if let Some(members) = literal_members(db, ty) {
        return Some(CastCheck::Members(members));
    }
    runtime_check_plan(db, env, file, ty).map(CastCheck::Kind)
}

/// whether a checked cast to `target` has no faithful runtime residue and must
/// degrade to an unchecked `typing.cast`: a protocol target that
/// `cast_check_plan` cannot validate structurally. this is what stops the
/// transpiler emitting `isinstance(value, <protocol>)`, which raises at runtime
pub fn cast_target_is_unverifiable_protocol<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    target: Type<'db>,
) -> bool {
    matches!(
        cast_check_plan_anywhere(db, env, file, target),
        Some(CastCheck::Unchecked)
    )
}

/// whether a call through `callee` produces a result whose type was derived
/// by substituting typevars: the declared return type mentions a typevar
/// (`def t[T]() -> T`), or the method is bound to a specialized generic
/// instance (`dict[str, int].get`), where the specialization itself is an
/// unverified annotation-level claim
pub(crate) fn call_result_is_typevar_derived<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    callee: Type<'db>,
) -> bool {
    match callee {
        Type::FunctionLiteral(function) => return_mentions_type_var(db, env, function),
        Type::BoundMethod(method) => {
            is_specialized_generic_instance(db, env, method.self_instance(db))
                || method
                    .function(db)
                    .is_some_and(|function| return_mentions_type_var(db, env, function))
        }
        _ => false,
    }
}

fn return_mentions_type_var<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    function: FunctionType<'db>,
) -> bool {
    function
        .signature(db)
        .overloads
        .iter()
        .any(|signature| mentions_type_var(db, env, signature.return_ty))
}

fn mentions_type_var<'db>(db: &'db dyn Db, env: &ProgramEnvironment<'db>, ty: Type<'db>) -> bool {
    any_over_type(db, env, ty, false, |nested| {
        matches!(nested, Type::TypeVar(_))
    })
}

/// whether `ty` is an instance whose static shape includes a generic
/// specialization — the runtime-unverifiable part of an annotation like
/// `list[str]`. element projections out of such values (subscripts, method
/// results, iteration) are where the specialization's claim is consumed
pub(crate) fn is_specialized_generic_instance<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> bool {
    match ty {
        Type::NominalInstance(instance) => {
            matches!(instance.class(db, env), ClassType::Generic(_))
        }
        // a generic protocol instance (`Iterator[str]`, `Sequence[int]`)
        // carries the same annotation-level specialization claim
        Type::ProtocolInstance(instance) => match instance.inner {
            Protocol::Materialized(_) => false,
            Protocol::FromClass(class) => matches!(*class, ClassType::Generic(_)),
            Protocol::Synthesized(_) => false,
        },
        // a TypedDict value is a plain dict at runtime; its per-key value
        // types are annotation-level claims just like a specialization
        Type::TypedDict(_) => true,
        Type::Union(union) => union
            .elements(db)
            .iter()
            .any(|element| is_specialized_generic_instance(db, env, *element)),
        _ => false,
    }
}

/// render `ty` as a second argument for a runtime `isinstance` check
/// (e.g. `str`, `(int, type(None))`), or `None` when the type has no
/// faithful shallow runtime test (protocols, callables, dynamic types,
/// unsolved typevars) or its name cannot be resolved at module scope in
/// `file`. the check is deliberately shallow: `list[str]` validates as
/// `list` — the element claim is validated at its own projection sites
pub(crate) fn runtime_check_target<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    ty: Type<'db>,
) -> Option<RuntimeSpelling> {
    target(db, env, file, ty, 0).map(|target| target.spelling())
}

/// The runtime soundness check for a value whose declared type is `ty`.
///
/// Prefers a [`CheckKind::Parametric`] deep check when `ty` is a user-defined
/// generic specialization whose instances carry `__orig_class__` (so the type
/// arguments are checkable at runtime); otherwise falls back to the shallow
/// [`CheckKind::Isinstance`] of `runtime_check_target`. `None` when neither
/// applies (no faithful runtime test).
pub(crate) fn runtime_check_plan<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    ty: Type<'db>,
) -> Option<CheckKind> {
    if let Some((alias, variances)) = parametric_soundness_spelling(db, env, file, ty) {
        return Some(CheckKind::Parametric {
            alias,
            variances: variances.iter().copied().map(variance_code).collect(),
        });
    }
    target(db, env, file, ty, 0).map(CheckKind::Isinstance)
}

/// [`runtime_check_plan`] for a *parameter*, whose type may be a hole rather than
/// a written type.
///
/// An unannotated parameter opens a hole bounded by everything the function
/// requires of it, and a hole has no faithful runtime test of its own — so asking
/// [`runtime_check_plan`] about one answers nothing, and the interpreted leg wrote
/// no check where the native backend was already enforcing the bound.
///
/// What the check is planned against is the part of that bound the source
/// *states*: the parameter's default. `def f(safe='/')` says `safe` is a `str`,
/// and if something else belonged there something else would be written. The rest
/// of the bound is recovered from how the body happens to use the parameter, and a
/// recovered requirement is not something to raise a `TypeError` over — it is a
/// sample, and it can be withdrawn.
pub(crate) fn parameter_runtime_check_plan<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    ty: Type<'db>,
) -> Option<CheckKind> {
    let stated = match ty {
        Type::TypeVar(typevar) => {
            let definition = typevar.typevar(db).definition(db)?;
            crate::types::inferred_signature::stated_parameter_bound(db, definition)?
        }
        // a written annotation is already the stated type
        written => written,
    };
    runtime_check_plan(db, env, file, stated)
}

/// whether a runtime check against `ty` must silently drop a type-argument
/// claim: `ty` carries a written generic specialization, but its arguments are
/// erased at runtime, so only the origin class can be tested. this is what
/// separates `list[int]` (a builtin, erased — only `list` is checkable) from
/// `A[int]` (a user generic, whose instances carry `__orig_class__`)
pub(crate) fn erases_type_arguments<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    ty: Type<'db>,
) -> bool {
    match ty {
        Type::NominalInstance(instance) => {
            let ClassType::Generic(alias) = instance.class(db, env) else {
                return false;
            };
            // a bare `list` infers as `list[Unknown]`: no argument was written,
            // so there is no claim to drop
            alias
                .specialization(db)
                .types(db)
                .iter()
                .any(|argument| !argument.is_dynamic())
                && parametric_soundness_spelling(db, env, file, ty).is_none()
        }
        Type::Union(union) => union
            .elements(db)
            .iter()
            .any(|element| erases_type_arguments(db, env, file, *element)),
        _ => false,
    }
}

/// whether a `cast` from `value_ty` to `target` needs no runtime verification
/// because the checker already proves the value is the target: a runtime check
/// would always pass, so it is redundant. this both saves the probe and avoids
/// emitting one that cannot run — a subscripted builtin (`list[int]`) whose
/// arguments are erased, or a subscripted protocol (`Sequence[object]`) whose
/// bare `isinstance` is itself a runtime error. gradual `Any`/`Unknown` values
/// are *not* subtypes of a concrete target, so their checks are kept
pub fn cast_is_redundant<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    value_ty: Type<'db>,
    target: Type<'db>,
) -> bool {
    value_ty.is_subtype_of(db, env, target)
}

/// the runtime variance code the `_parametric_is` probe expects
fn variance_code(variance: ArgVariance) -> u8 {
    match variance {
        ArgVariance::Invariant => 0,
        ArgVariance::Covariant => 1,
        ArgVariance::Contravariant => 2,
        ArgVariance::Bivariant => 3,
    }
}

fn target<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    ty: Type<'db>,
    depth: u8,
) -> Option<CheckTarget> {
    if depth > 8 {
        return None;
    }
    // literals promote to their instance form (`Literal[3]` → `int`,
    // `LiteralString` → `str`, enum literals → the enum class)
    let ty = ty.promote_numbers_in(db, env, file);
    match ty {
        Type::NominalInstance(instance) => {
            if ty.is_none(db) {
                return Some(CheckTarget::NoneType);
            }
            let class = instance.class(db, env);
            let literal = class.class_literal(db);
            // `object` always passes — a check would validate nothing
            if literal.is_known(db, KnownClass::Object) {
                return None;
            }
            class_target(db, env, file, literal)
        }
        Type::Union(union) => {
            let mut parts: Vec<CheckTarget> = Vec::new();
            for element in union.elements(db) {
                let part = target(db, env, file, *element, depth + 1)?;
                if !parts.contains(&part) {
                    parts.push(part);
                }
            }
            match parts.len() {
                0 => None,
                1 => parts.pop(),
                // isinstance accepts nested tuples, so union parts that are
                // themselves rendered unions compose without flattening
                _ => Some(CheckTarget::AnyOf(parts)),
            }
        }
        // a TypedDict inhabitant is a plain dict at runtime
        Type::TypedDict(_) => builtin_target(db, env, file, "dict"),
        // a class literal can only be the class
        Type::ClassLiteral(_) => builtin_target(db, env, file, "type"),
        Type::GenericAlias(_) | Type::SubclassOf(_) => Some(CheckTarget::ClassValue),
        Type::TypeIs(_) | Type::TypeGuard(_) => builtin_target(db, env, file, "bool"),
        Type::TypeAlias(alias) => target(db, env, file, alias.value_type(db), depth + 1),
        // a range the source declared is kept exact by promotion, and is checked exactly: the
        // values it holds are what a check of it is for, and its class admits a `bool`
        Type::LiteralValue(literal)
            if let LiteralValueTypeKind::IntRange(range) = literal.kind() =>
        {
            let interval = range.interval(db);
            Some(CheckTarget::IntRange {
                start: interval.lower(),
                stop: interval.stop(),
            })
        }
        // any other literal the source declared (`cast(1 | 2, v)`, `-> 1`) is kept exact by
        // promotion too, and is checked against its class as an inferred one is
        Type::LiteralValue(literal) => {
            target(db, env, file, literal.fallback_instance(db, env), depth + 1)
        }
        _ => None,
    }
}

/// resolve the runtime name for `literal` as seen from module scope in
/// `file`: either the module binds the class's name to this exact class
/// (definition or import), or the name is unbound and the class is a
/// builtin so the bare name reaches it. whether the name holds that binding
/// where the check runs is the site's to ask ([`RuntimeSpelling::unbound_read`])
fn class_target<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    literal: ClassLiteral<'db>,
) -> Option<CheckTarget> {
    let name = literal.name(db);
    match explicit_global_symbol(db, semantic_index(db, env.program_file_of(db, file)), name).place
    {
        Place::Defined(defined) if defined.ty == Type::ClassLiteral(literal) => {
            Some(CheckTarget::Class(RuntimeSpelling::global(db, file, name)))
        }
        Place::Undefined if class_is_builtin(db, literal) => {
            Some(CheckTarget::Class(RuntimeSpelling::text(name.as_str())))
        }
        _ => None,
    }
}

fn class_is_builtin<'db>(db: &'db dyn Db, literal: ClassLiteral<'db>) -> bool {
    file_to_module(db, literal.program_file(db).resolver_file(db))
        .is_some_and(|module| module.is_known(db, KnownModule::Builtins))
}

/// a builtin referenced by bare name is only trustworthy when the module
/// does not rebind that name
fn builtin_target<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    name: &str,
) -> Option<CheckTarget> {
    match explicit_global_symbol(db, semantic_index(db, env.program_file_of(db, file)), name).place
    {
        Place::Undefined => Some(CheckTarget::Class(RuntimeSpelling::text(name))),
        Place::Defined(_) => None,
    }
}

/// selects which parameter of a call an argument binds to, for
/// `parameter_check_plan`
#[derive(Clone, Copy)]
pub enum ArgSelector<'a> {
    /// a positional argument at the given 0-based index (after any bound
    /// `self`/`cls`, which the bound-method signature already drops)
    Positional(usize),
    /// a keyword argument passed by name
    Keyword(&'a str),
}

/// the runtime soundness check for the parameter that `selector` binds to in
/// a call through `callee`, or `None` when the boundary can't be validated
/// faithfully: a non-function callee, an overloaded signature (overload
/// resolution is ty's job, and the wrong overload's parameter type would be
/// misleading), a variadic / unmatched / unannotated parameter, or a
/// parameter type with no runtime test. deliberately conservative —
/// a missed check is a no-op, a wrong one changes semantics
pub(crate) fn parameter_check_plan<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    callee: Type<'db>,
    selector: ArgSelector<'_>,
) -> Option<CheckKind> {
    let signature = single_signature(db, callee)?;
    let parameters = signature.parameters();
    let parameter = match selector {
        ArgSelector::Positional(index) => parameters.get_positional(index)?,
        ArgSelector::Keyword(name) => parameters.keyword_by_name(name).map(|(_, p)| p)?,
    };
    // `*args` / `**kwargs` collect many values into a container — the
    // annotation describes the element, not the argument as passed, so a
    // direct isinstance would be wrong
    if parameter.is_variadic() || parameter.is_keyword_variadic() {
        return None;
    }
    runtime_check_plan(db, env, file, parameter.annotated_type())
}

/// the sole overload of `callee`'s signature, or `None` if `callee` is not a
/// plain function / bound method or is overloaded
pub(crate) fn single_signature<'db>(
    db: &'db dyn Db,
    callee: Type<'db>,
) -> Option<crate::types::signatures::Signature<'db>> {
    let signature: CallableSignature<'db> = match callee {
        Type::FunctionLiteral(function) => function.signature(db).clone(),
        Type::BoundMethod(method) if let Some(signatures) = method.bound_signatures(db) => {
            signatures.clone()
        }
        _ => return None,
    };
    let [overload] = signature.overloads.as_slice() else {
        return None;
    };
    Some(overload.clone())
}
