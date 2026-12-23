//! parametric type tests (basedpython)
//!
//! `x is list[int]` (keyword form) tests a value against a *specialization*,
//! which plain `isinstance` cannot do — `isinstance(x, list[int])` is a
//! runtime `TypeError`, and the builtins erase their type arguments anyway.
//! the test is resolved rust-style, from static types at compile time, with
//! a runtime residue only where one is needed:
//!
//! - the value's type is fully known → the test folds to `True` / `False`
//!   (invariant, exact arguments — `list[object]` is never `list[int]`)
//! - the value's type mentions reified type parameters → the test unifies
//!   structurally and lowers to equality checks of the reified cells:
//!   `x: T` is `list[int]` → `T == list[int]`; `x: list[T]` is `list[int]`
//!   → `T == int`
//! - the value is undecidable statically (a mixed union, a dynamic value) →
//!   probe at runtime. the probe ([`PARAMETRIC_IS`]) unwinds the value:
//!   its reified `__orig_class__` (stamped by `A[int](…)`) and every generic
//!   base declared across `type(value).__mro__` (`__orig_bases__`). a concrete
//!   subclass that fixes the arguments is checkable this way even against a
//!   builtin or abc target — `class B(list[int])` records `list[int]`, so
//!   `B() is list[int]` and `B() is Sequence[int]` both answer True; a bare
//!   `list` records nothing and answers False. the narrowing is positive-only,
//!   so a False never narrows unsoundly. no element-witness heuristic is used:
//!   the arguments come from the class's declared bases, never from peeking at a
//!   runtime element
//! - the value is undecidable and the target is a *protocol* → its members are
//!   checked structurally against the value's reified annotations
//!   ([`PROTOCOL_IS`]): a data member against the value's class
//!   annotation, a method member against the value method's parameter and
//!   return annotations. only a protocol with a member whose specialized type
//!   has no runtime spelling stays an error (`erased-type-check`)
//!
//! a union rhs (`x is A[int] | object`) is the disjunction of its arms — each
//! arm lowered by its own kind — never a runtime `isinstance(x, A[int] |
//! object)`, which a parameterized arm makes a `TypeError`
//!
//! a subscripted rhs that is *not* a generic class (`x is candidates[0]`)
//! falls back to the ordinary `isinstance` lowering that
//! [`identity_swap`](super::identity_swap) applies to every other rhs
//!
//! # shared with the checked cast
//!
//! [`build_predicate`] is the core of this pass *and* of
//! [`checked_cast`](super::checked_cast): both ask one question — does this
//! value satisfy this type at runtime — over the same [`ParametricIsPlan`],
//! built from the same type expression. they differ in one parameter,
//! [`ProbeStrictness`]: an `is`-test must *earn* a `True` (it narrows) while a
//! cast is an assertion that only holds the value to arguments the runtime can
//! actually see
//!
//! [`PARAMETRIC_IS`]: crate::runtime::PARAMETRIC_IS
//! [`PROTOCOL_IS`]: crate::runtime::PROTOCOL_IS

use std::collections::BTreeSet;

use ruff_python_ast::helpers::{negated_narrowing_predicate, predicate_guard};
use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{self as ast, CmpOp, Expr, PySourceType, Stmt};
use ruff_python_trivia::{SimpleTokenKind, SimpleTokenizer};
use ruff_text_size::{Ranged, TextRange};
use ty_python_semantic::{
    ArgVariance, ParametricIsPlan, ProtocolMemberCheck, RuntimeSpelling, TargetSpelling,
};

use super::ast_driver::{Fragment, PassContext, TypeAwarePass};
use super::operand::Operand;
use super::repeated_underscore::WrittenNames;
use super::type_expr_walker::{predicate_types, predicate_types_in};
use crate::functions::FunctionRecord;
use crate::type_info::TypeInfo;

/// render a variance-code list as the python tuple literal `_parametric_is`
/// takes as its `variances` argument (`(0,)`, `(0, 1)`)
pub(crate) fn variance_tuple(variances: &[u8]) -> String {
    match variances {
        [single] => format!("({single},)"),
        _ => format!(
            "({})",
            variances
                .iter()
                .map(u8::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// the runtime variance code `_by_variance_ok` expects
fn variance_code(variance: ArgVariance) -> u8 {
    variance.code()
}

/// render a protocol member list as the python list literal `_by_protocol_is`
/// takes as its `members` argument. shared with the checked cast, which
/// validates the same structural claim. each entry is a kind-tagged tuple:
/// `("attr", name, type, variance)` or `("method", name, [(type, variance),
/// …], return_or_None)`
fn protocol_members_literal(
    written: WrittenNames,
    checks: &[ProtocolMemberCheck],
) -> Vec<Fragment> {
    let type_variance = |(expected, variance): &(RuntimeSpelling, ArgVariance)| {
        format!(
            "({}, {})",
            written.spelled(expected),
            variance_code(*variance)
        )
    };
    let mut fragments = vec![Fragment::Lit("[".to_owned())];
    for (index, check) in checks.iter().enumerate() {
        if index > 0 {
            fragments.push(Fragment::Lit(", ".to_owned()));
        }
        let (kind, name, rest) = match check {
            ProtocolMemberCheck::Attribute {
                name,
                expected,
                variance,
            } => (
                "attr",
                name,
                format!(
                    "{}, {}",
                    written.spelled(expected),
                    variance_code(*variance)
                ),
            ),
            ProtocolMemberCheck::Method { name, params, ret } => {
                let params = params
                    .iter()
                    .map(type_variance)
                    .collect::<Vec<_>>()
                    .join(", ");
                let ret = ret.as_ref().map_or("None".to_owned(), type_variance);
                ("method", name, format!("[{params}], {ret}"))
            }
        };
        fragments.extend([
            Fragment::Lit("(".to_owned()),
            Fragment::Str(kind.to_owned()),
            Fragment::Lit(", ".to_owned()),
            Fragment::Str(name.clone()),
            Fragment::Lit(format!(", {rest})")),
        ]);
    }
    fragments.push(Fragment::Lit("]".to_owned()));
    fragments
}

/// how a runtime probe treats a value that carries no reification
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProbeStrictness {
    /// no reification → no match. an `is`-test must *earn* its positive answer,
    /// since a `True` narrows
    Strict,
    /// no reification → the base class test is the whole guarantee. a checked
    /// cast is an assertion, so arguments it cannot see are not held against the
    /// value (`[1, 2] cast list[int]` stays legal)
    Lenient,
}

/// what a built predicate needs from the preamble, and what it proved
#[derive(Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent yes/no facts about one built predicate; grouping them \
              would only rename the same flags"
)]
pub(crate) struct PredicateNeeds {
    /// the predicate calls `_parametric_is` / `_parametric_is_lenient`
    pub(crate) parametric_runtime: bool,
    /// the predicate calls `_by_protocol_is`
    pub(crate) protocol_runtime: bool,
    /// the predicate calls `_by_conforms`
    pub(crate) conformance_runtime: bool,
    /// the predicate calls `_by_pattern_is`
    pub(crate) pattern_runtime: bool,
    /// the predicate calls `_by_cell_is`
    pub(crate) cell_runtime: bool,
    /// no arm carried a parametric claim — a plain `isinstance` covers the whole
    /// target, so a caller may use its compact shallow form instead
    pub(crate) all_plain: bool,
    /// every arm folded to `True`; the check is redundant
    pub(crate) all_true: bool,
    /// some arm has no faithful runtime check
    pub(crate) erased: bool,
    /// the predicate mentions the value; when it doesn't (a static fold, a
    /// reified-cell comparison) the caller must keep an effectful value alive
    /// itself
    pub(crate) references_value: bool,
}

impl PredicateNeeds {
    fn new() -> Self {
        Self {
            all_plain: true,
            all_true: true,
            ..Self::default()
        }
    }
}

/// where a predicate mentions the value or the target
#[derive(Clone, Copy)]
pub(crate) enum Place {
    /// an argument of the call that makes the test
    Argument,
    /// an operand of the comparison that is the test
    Compared,
}

impl Place {
    fn operand(self, expr: &Expr) -> Fragment {
        Fragment::Operand(match self {
            Place::Argument => Operand::element(expr),
            Place::Compared => Operand::compared(expr),
        })
    }
}

/// the bare (non-negated) runtime predicate for one target arm, referencing the
/// value through `value_ref` so the caller controls how it is bound.
///
/// this is the shared core of `x is T` and `x cast T`: both ask the same
/// question — does this value satisfy this type at runtime — and differ only in
/// `probe`, which decides what an unreified value means.
fn arm_predicate(
    types: &dyn TypeInfo,
    written: WrittenNames,
    value_ref: &dyn Fn(Place) -> Fragment,
    value_expr: &Expr,
    arm: &Expr,
    probe: ProbeStrictness,
    needs: &mut PredicateNeeds,
) -> Vec<Fragment> {
    let Some(plan) = types.parametric_is_plan(value_expr, arm) else {
        needs.all_true = false;
        needs.references_value = true;
        return vec![
            Fragment::Lit(format!("{}(", written.builtin("isinstance"))),
            value_ref(Place::Argument),
            Fragment::Lit(", ".to_owned()),
            Fragment::Operand(Operand::element(arm)),
            Fragment::Lit(")".to_owned()),
        ];
    };
    fragments_for_plan(types, written, plan, value_ref, arm, probe, needs)
}

/// the fragments one already-classified plan lowers to. split out from
/// [`arm_predicate`] so a union plan can build its arms, which the source need
/// not spell separately — a PEP 695 alias names a whole union with one word
pub(crate) fn fragments_for_plan(
    types: &dyn TypeInfo,
    written: WrittenNames,
    plan: ParametricIsPlan,
    value_ref: &dyn Fn(Place) -> Fragment,
    arm: &Expr,
    probe: ProbeStrictness,
    needs: &mut PredicateNeeds,
) -> Vec<Fragment> {
    // a union reports through its arms instead: a disjunction of plain
    // `isinstance` calls is still a plain check, and it holds as soon as one arm
    // does
    if !matches!(plan, ParametricIsPlan::Union(_)) {
        if !matches!(
            plan,
            ParametricIsPlan::Isinstance(_) | ParametricIsPlan::Unresolved
        ) {
            needs.all_plain = false;
        }
        if !matches!(plan, ParametricIsPlan::Fold(true)) {
            needs.all_true = false;
        }
    }
    match plan {
        // an erased arm can't be checked at runtime; ty reports the error (a
        // union arm may not silently fold to `False` — that would be unsound —
        // so the checker rejects it), and the lowering is the constant it is
        ParametricIsPlan::ErasedTarget(_) => {
            needs.erased = true;
            vec![Fragment::Lit("False".to_owned())]
        }
        ParametricIsPlan::Fold(false) => vec![Fragment::Lit("False".to_owned())],
        ParametricIsPlan::Fold(true) => vec![Fragment::Lit("True".to_owned())],
        ParametricIsPlan::TokenEq { class, tokens } => {
            let mut frags = vec![Fragment::Lit("(".to_owned())];
            // the cells give the arguments, and the value is asked for the class
            if let Some(class) = &class {
                needs.references_value = true;
                frags.push(Fragment::Lit(format!("{}(", written.builtin("isinstance"))));
                frags.push(value_ref(Place::Argument));
                frags.push(Fragment::Lit(", ".to_owned()));
                frags.push(Fragment::Code(written.spelled(class)));
                frags.push(Fragment::Lit(") and ".to_owned()));
            }
            for (index, (name, target)) in tokens.iter().enumerate() {
                let lead = if index == 0 { "" } else { " and " };
                frags.push(Fragment::Lit(format!("{lead}{name} == ")));
                frags.push(Fragment::Operand(Operand::compared(target)));
            }
            frags.push(Fragment::Lit(")".to_owned()));
            frags
        }
        // an `is` test against a target only a record could answer is the checker's error, and
        // lowers as a rejected arm does
        ParametricIsPlan::Probe {
            holds_no_record: true,
            ..
        } if probe == ProbeStrictness::Strict => {
            needs.erased = true;
            vec![Fragment::Lit("False".to_owned())]
        }
        ParametricIsPlan::Probe {
            target, variances, ..
        } => {
            needs.parametric_runtime = true;
            needs.references_value = true;
            let codes: Vec<u8> = variances.iter().copied().map(variance_code).collect();
            let call = match probe {
                ProbeStrictness::Strict => "_parametric_is(",
                ProbeStrictness::Lenient => "_parametric_is_lenient(",
            };
            let mut frags = vec![
                Fragment::Lit(call.to_owned()),
                value_ref(Place::Argument),
                Fragment::Lit(", ".to_owned()),
                target_fragment(written, &target, arm, Place::Argument),
            ];
            frags.push(Fragment::Lit(format!(", {})", variance_tuple(&codes))));
            frags
        }
        ParametricIsPlan::ProtocolStructural(checks) => {
            needs.protocol_runtime = true;
            needs.references_value = true;
            let mut frags = vec![
                Fragment::Lit("_by_protocol_is(".to_owned()),
                value_ref(Place::Argument),
                Fragment::Lit(", ".to_owned()),
            ];
            frags.extend(protocol_members_literal(written, &checks));
            frags.push(Fragment::Lit(")".to_owned()));
            frags
        }
        // nothing is known about the target, so the source's own spelling is
        // the only thing to test against — and the error that left it unknown
        // is already reported
        // an interface something visibly conforms to cannot be answered by
        // `isinstance`: a conforming type is not a subclass. the registry
        // answers first, and a value nothing registered falls back to carrying
        // the requirements
        ParametricIsPlan::Conformance {
            target, members, ..
        } => {
            needs.references_value = true;
            needs.conformance_runtime = true;
            let mut frags = vec![
                Fragment::Lit("_by_conforms(".to_owned()),
                value_ref(Place::Argument),
                Fragment::Lit(", ".to_owned()),
                target_fragment(written, &target, arm, Place::Argument),
                Fragment::Lit(", (".to_owned()),
            ];
            for name in &members {
                frags.push(Fragment::Str(name.clone()));
                frags.push(Fragment::Lit(", ".to_owned()));
            }
            frags.push(Fragment::Lit("))".to_owned()));
            frags
        }
        // the checker could not read the target as a type. that is how a unit
        // enum variant arrives: the enum lowering has already rewritten it into
        // a singleton instance, so what the source named as a type names a
        // value here — and identity is the test for a value. anything else
        // keeps the plain instance check, and whatever left the target unknown
        // is already reported where it is written
        ParametricIsPlan::Unresolved => {
            needs.references_value = true;
            if types.is_plain_value(arm) {
                return vec![
                    value_ref(Place::Compared),
                    Fragment::Lit(" is ".to_owned()),
                    Fragment::Operand(Operand::compared(arm)),
                ];
            }
            vec![
                Fragment::Lit(format!("{}(", written.builtin("isinstance"))),
                value_ref(Place::Argument),
                Fragment::Lit(", ".to_owned()),
                Fragment::Operand(Operand::element(arm)),
                Fragment::Lit(")".to_owned()),
            ]
        }
        ParametricIsPlan::Cell(cell) => {
            needs.references_value = true;
            needs.cell_runtime = true;
            vec![
                Fragment::Lit("_by_cell_is(".to_owned()),
                value_ref(Place::Argument),
                Fragment::Lit(format!(", {})", written.spelled(&cell))),
            ]
        }
        ParametricIsPlan::Isinstance(target) => {
            needs.references_value = true;
            let mut frags = vec![
                Fragment::Lit(format!("{}(", written.builtin("isinstance"))),
                value_ref(Place::Argument),
                Fragment::Lit(", ".to_owned()),
            ];
            frags.push(target_fragment(written, &target, arm, Place::Argument));
            frags.push(Fragment::Lit(")".to_owned()));
            frags
        }
        // `None` is a value, not a class, so `isinstance` cannot take it — and
        // there is only one `None`, which makes identity the whole test
        // a bare `Callable` asks exactly what `callable()` answers
        ParametricIsPlan::IsCallable => {
            needs.references_value = true;
            vec![
                Fragment::Lit(format!("{}(", written.builtin("callable"))),
                value_ref(Place::Argument),
                Fragment::Lit(")".to_owned()),
            ]
        }
        ParametricIsPlan::IsNone => {
            needs.references_value = true;
            vec![
                value_ref(Place::Compared),
                Fragment::Lit(" is None".to_owned()),
            ]
        }
        // the class guard is not redundant: python's `1 == True` would let a
        // `bool` satisfy `Literal[1]` without it
        ParametricIsPlan::Equality { class, value } => {
            needs.references_value = true;
            vec![
                Fragment::Lit(format!("({}(", written.builtin("type"))),
                value_ref(Place::Argument),
                Fragment::Lit(format!(") is {} and ", written.builtin(&class))),
                value_ref(Place::Compared),
                Fragment::Lit(" == ".to_owned()),
                target_fragment(written, &value, arm, Place::Compared),
                Fragment::Lit(")".to_owned()),
            ]
        }
        ParametricIsPlan::Identity(target) => {
            needs.references_value = true;
            vec![
                value_ref(Place::Compared),
                Fragment::Lit(" is ".to_owned()),
                target_fragment(written, &target, arm, Place::Compared),
            ]
        }
        ParametricIsPlan::Subclass(target) => {
            needs.references_value = true;
            let mut frags = vec![
                Fragment::Lit(format!("({}(", written.builtin("isinstance"))),
                value_ref(Place::Argument),
            ];
            frags.push(Fragment::Lit(format!(
                ", {}) and {}(",
                written.builtin("type"),
                written.builtin("issubclass")
            )));
            frags.push(value_ref(Place::Argument));
            frags.push(Fragment::Lit(", ".to_owned()));
            frags.push(target_fragment(written, &target, arm, Place::Argument));
            frags.push(Fragment::Lit("))".to_owned()));
            frags
        }
        // a template literal type is a set of strings; the regular expression
        // ty built spells exactly the strings it produces
        ParametricIsPlan::Pattern(pattern) => {
            needs.pattern_runtime = true;
            needs.references_value = true;
            vec![
                Fragment::Lit("_by_pattern_is(".to_owned()),
                value_ref(Place::Argument),
                Fragment::Lit(", ".to_owned()),
                Fragment::Str(pattern),
                Fragment::Lit(")".to_owned()),
            ]
        }
        // a range holds exact ints only, so the class guard keeps out a `bool` and an instance
        // of a subclass of `int`, whichever value it compares as
        ParametricIsPlan::IntRange { lower, upper } => {
            needs.references_value = true;
            int_range_test(written, value_ref, lower, upper)
        }
        // a value satisfies a union as soon as one arm holds
        ParametricIsPlan::Union(arms) => {
            let mut frags = vec![Fragment::Lit("(".to_owned())];
            let mut any_true = false;
            for (index, arm_plan) in arms.iter().enumerate() {
                if index > 0 {
                    frags.push(Fragment::Lit(" or ".to_owned()));
                }
                any_true |= matches!(arm_plan, ParametricIsPlan::Fold(true));
                frags.extend(fragments_for_plan(
                    types,
                    written,
                    arm_plan.clone(),
                    value_ref,
                    arm,
                    probe,
                    needs,
                ));
            }
            frags.push(Fragment::Lit(")".to_owned()));
            if any_true {
                needs.all_true = true;
            }
            frags
        }
    }
}

/// `(type(value) is int and lower <= value <= upper)`, the test of a range target, with an open
/// end left out of the comparison
fn int_range_test(
    written: WrittenNames,
    value_ref: &dyn Fn(Place) -> Fragment,
    lower: Option<i64>,
    upper: Option<i64>,
) -> Vec<Fragment> {
    let mut frags = vec![
        Fragment::Lit(format!("({}(", written.builtin("type"))),
        value_ref(Place::Argument),
        Fragment::Lit(format!(") is {}", written.builtin("int"))),
    ];
    if lower.is_some() || upper.is_some() {
        frags.push(Fragment::Lit(" and ".to_owned()));
        if let Some(lower) = lower {
            frags.push(Fragment::Lit(format!("{lower} <= ")));
        }
        frags.push(value_ref(Place::Compared));
        if let Some(upper) = upper {
            frags.push(Fragment::Lit(format!(" <= {upper}")));
        }
    }
    frags.push(Fragment::Lit(")".to_owned()));
    frags
}

/// how a plan's target is written: its own spelling, or the source the target
/// was written as when the plan carries none
fn target_fragment(
    written: WrittenNames,
    target: &TargetSpelling,
    arm: &Expr,
    place: Place,
) -> Fragment {
    match target {
        TargetSpelling::Written => place.operand(arm),
        // a rebuilt target may hold a value of its own, such as the string a literal type
        // stands for
        TargetSpelling::Rebuilt(spelling) => Fragment::Code(written.spelled(spelling)),
    }
}

/// the full runtime predicate for a target expression. shared by `is` and
/// `cast`.
///
/// A union target needs no splitting here: the target is a type expression, so
/// its type is the union and the plan carries one arm per member — including
/// the arms of a union the source never spelled as one.
pub(crate) fn build_predicate(
    types: &dyn TypeInfo,
    written: WrittenNames,
    value_ref: &dyn Fn(Place) -> Fragment,
    value_expr: &Expr,
    target: &Expr,
    probe: ProbeStrictness,
) -> (Vec<Fragment>, PredicateNeeds) {
    let mut needs = PredicateNeeds::new();
    let frags = arm_predicate(
        types, written, value_ref, value_expr, target, probe, &mut needs,
    );
    (frags, needs)
}

/// whether replacing an expression may drop it without losing effects
fn effect_free(expr: &Expr) -> bool {
    matches!(expr, Expr::Name(_)) || expr.is_literal_expr()
}

struct ParametricIs<'src, 'ti> {
    source: &'src str,
    written: WrittenNames<'src>,
    types: &'ti dyn TypeInfo,
    /// the narrowing predicates written as a type
    predicate_types: Vec<TextRange>,
    /// each type tested against so far, with the parts of it the test passes through
    types_left_out: Vec<(TextRange, Vec<TextRange>)>,
    edits: Vec<(TextRange, Vec<Fragment>)>,
    /// the runtime helpers the predicates emitted so far call
    runtimes: BTreeSet<PredicateRuntime>,
}

impl ParametricIs<'_, '_> {
    /// the folded / token result expression, with the lhs kept alive when it
    /// may have effects (`(g(), True)[1]` evaluates then discards it)
    fn with_lhs_effects(lhs: &Expr, result: Vec<Fragment>) -> Vec<Fragment> {
        if effect_free(lhs) {
            return result;
        }
        let mut frags = vec![Fragment::Lit("(".to_owned()), Place::Argument.operand(lhs)];
        frags.push(Fragment::Lit(", ".to_owned()));
        frags.extend(result);
        frags.push(Fragment::Lit(")[1]".to_owned()));
        frags
    }

    /// `lhs is rhs` for a single (non-union) target, built by the shared
    /// predicate builder and then wrapped for this form: negation, and keeping
    /// an effectful lhs alive when the predicate doesn't mention it
    fn lower_pair(&mut self, lhs: &Expr, rhs: &Expr, negate: bool) -> Vec<Fragment> {
        // a predicate may mention the value more than once — a union tests each
        // arm, an equality also checks the class — so an effectful left operand
        // is bound to a lambda parameter and evaluated once. counting the
        // references is what tells the two cases apart: a single mention needs
        // no binding, and the lambda would only obscure the output
        let mentions = std::cell::Cell::new(0usize);
        let counting = |place: Place| {
            mentions.set(mentions.get() + 1);
            place.operand(lhs)
        };
        let (frags, needs) = build_predicate(
            self.types,
            self.written,
            &counting,
            lhs,
            rhs,
            ProbeStrictness::Strict,
        );
        let via_lambda = mentions.get() > 1 && !effect_free(lhs);
        let (frags, needs) = if via_lambda {
            let param = |_: Place| Fragment::Lit(UNION_VALUE_PARAM.to_owned());
            build_predicate(
                self.types,
                self.written,
                &param,
                lhs,
                rhs,
                ProbeStrictness::Strict,
            )
        } else {
            (frags, needs)
        };
        self.runtimes.extend(PredicateRuntime::used(&needs));

        // a predicate that folded to a constant inverts in place rather than
        // growing a `not`
        if let [Fragment::Lit(literal)] = frags.as_slice()
            && let Some(folded) = match literal.as_str() {
                "True" => Some(true),
                "False" => Some(false),
                _ => None,
            }
        {
            let value = if folded != negate { "True" } else { "False" };
            return Self::with_lhs_effects(lhs, vec![Fragment::Lit(value.to_owned())]);
        }

        // `x is not None` rather than `not x is None`: the same test, and the
        // one a reader (and every linter) expects. an identity predicate is the
        // only shape python can negate in place, and it is spelled with the
        // operator in a literal fragment of its own
        if negate
            && let [value, Fragment::Lit(operator), rest @ ..] = frags.as_slice()
            && operator.starts_with(" is ")
        {
            let mut negated = vec![
                value.clone(),
                Fragment::Lit(operator.replacen(" is ", " is not ", 1)),
            ];
            negated.extend_from_slice(rest);
            return negated;
        }

        let mut result = Vec::new();
        if negate {
            result.push(Fragment::Lit("not ".to_owned()));
        }
        if via_lambda {
            result.push(Fragment::Lit("(".to_owned()));
            result.push(Fragment::Function(
                "lambda".to_owned(),
                FunctionRecord::Helper,
            ));
            result.push(Fragment::Lit(format!(" {UNION_VALUE_PARAM}: ")));
            result.extend(frags);
            result.push(Fragment::Lit(")(".to_owned()));
            result.push(Place::Argument.operand(lhs));
            result.push(Fragment::Lit(")".to_owned()));
            return result;
        }
        result.extend(frags);
        if needs.references_value {
            result
        } else {
            Self::with_lhs_effects(lhs, result)
        }
    }

    /// whether `range` is in a type tested against that the test is written without
    fn is_left_out(&self, range: TextRange) -> bool {
        self.types_left_out.iter().any(|(target, kept)| {
            target.contains_range(range) && !kept.iter().any(|kept| kept.contains_range(range))
        })
    }

    fn process_compare(&mut self, compare: &ast::ExprCompare) {
        let mut lhs: &Expr = compare.first_operand();
        for (index, rhs) in compare.comparators().iter().enumerate() {
            // every type test is lowered here, whatever shape its target was
            // written in. the plan comes from the target's *type*, so a target
            // the source spells as one word (`x is Alias`) and the union that
            // word stands for reach the same lowering
            if compare.is_type_test(index, PySourceType::BasedPython) {
                let negate = compare.ops.get(index) == Some(&CmpOp::IsNot);
                let (opening, closing) = paren_padding(self.source, lhs, rhs);
                let mut replacement = Vec::new();
                replacement.push(Fragment::Lit("(".repeat(opening)));
                replacement.extend(self.lower_pair(lhs, rhs, negate));
                replacement.push(Fragment::Lit(")".repeat(closing)));
                let pair_range = TextRange::new(lhs.range().start(), rhs.range().end());
                self.predicate_types
                    .extend(predicate_types_in(rhs, self.types));
                self.types_left_out.push((
                    rhs.range(),
                    replacement
                        .iter()
                        .filter_map(Fragment::passthrough)
                        .filter(|span| rhs.range().contains_range(*span))
                        .collect(),
                ));
                self.edits.push((pair_range, replacement));
            }
            lhs = rhs;
        }
    }
}

/// a runtime helper one of the emitted predicates calls. the preamble emits one
/// definition per helper a pass actually used, in this order — `_parametric_is`
/// and `_by_protocol_is` must precede the predicates that call them
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum PredicateRuntime {
    Parametric,
    Protocol,
    Conformance,
    Pattern,
    Cell,
}

impl PredicateRuntime {
    /// the runtime helpers the emitted predicate calls by name. what each of
    /// those in turn needs is settled in [`crate::runtime`], off the calls in
    /// their own bodies
    pub(crate) fn helpers(self) -> &'static [crate::runtime::Helper] {
        match self {
            // both strictnesses are spelled at the use site — which one a probe
            // gets depends on how much the checker could already settle — so
            // the pair travels together
            Self::Parametric => &[
                crate::runtime::PARAMETRIC_IS,
                crate::runtime::PARAMETRIC_IS_LENIENT,
            ],
            // `_by_lit` is spelled into the member list itself, not just called
            // from inside the check, so it travels with the protocol runtime
            Self::Protocol => &[crate::runtime::PROTOCOL_IS, crate::runtime::LITERAL],
            Self::Conformance => super::conformance::WITNESS_HELPERS,
            Self::Pattern => &[crate::runtime::PATTERN_IS],
            Self::Cell => &[crate::runtime::CELL_IS],
        }
    }

    /// the helpers `needs` recorded, in preamble order
    pub(crate) fn used(needs: &PredicateNeeds) -> impl Iterator<Item = Self> {
        [
            needs.parametric_runtime.then_some(Self::Parametric),
            needs.protocol_runtime.then_some(Self::Protocol),
            needs.conformance_runtime.then_some(Self::Conformance),
            needs.pattern_runtime.then_some(Self::Pattern),
            needs.cell_runtime.then_some(Self::Cell),
        ]
        .into_iter()
        .flatten()
    }
}

/// the lambda parameter that binds an effectful test value for a predicate that
/// mentions it more than once. unlikely to collide: an `is`-target is a type
/// expression, and this name would have to appear free inside one
const UNION_VALUE_PARAM: &str = "_by_is_value";

/// how many parentheses a replacement for one comparison pair must supply
/// itself, because the source wrote them around an operand rather than around
/// the pair.
///
/// An operand's range stops inside its own parentheses, so the pair
/// `lhs.start() .. rhs.end()` of `(a) is str` swallows the `)` while leaving the
/// `(` outside it. Rather than guess which outer `(` that was — the `(` of an
/// enclosing call looks exactly the same — the replacement closes what it
/// swallowed and opens what the source will close after it.
fn paren_padding(source: &str, lhs: &Expr, rhs: &Expr) -> (usize, usize) {
    let gap = TextRange::new(lhs.range().end(), rhs.range().start());
    let tokens: Vec<_> = SimpleTokenizer::new(source, gap).skip_trivia().collect();
    // parens closing around the left operand come first in the gap, parens
    // opening around the right operand last; the operator sits between them
    let closing = tokens
        .iter()
        .take_while(|token| token.kind() == SimpleTokenKind::RParen)
        .count();
    let opening = tokens
        .iter()
        .rev()
        .take_while(|token| token.kind() == SimpleTokenKind::LParen)
        .count();
    (opening, closing)
}

impl<'ast> Visitor<'ast> for ParametricIs<'_, '_> {
    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &'ast Expr) {
        // the `x is int` a callable type returns, `(x: object) -> (x is int)`, is the
        // narrowing predicate the callable lowering writes as `TypeIs`, not a type test
        if let Expr::CallableType(callable) = expr
            && (predicate_guard(&callable.returns).is_some()
                || negated_narrowing_predicate(&callable.returns).is_some())
        {
            if let Some(receiver) = &callable.receiver {
                self.visit_expr(receiver);
            }
            for argument in &callable.args {
                self.visit_expr(argument);
            }
            return;
        }
        // these are types wherever they are written
        let is_type = match expr {
            Expr::CallableType(_) | Expr::ProtocolType(_) => true,
            Expr::Tuple(tuple) => tuple.is_anon_named_tuple,
            _ => false,
        };
        if is_type {
            self.predicate_types
                .extend(predicate_types_in(expr, self.types));
        }
        if let Expr::Compare(compare) = expr {
            // a narrowing predicate written as a type is no test, and a test in a type the
            // probe is written without is not evaluated
            if !self.predicate_types.contains(&compare.range())
                && !self.is_left_out(compare.range())
            {
                self.process_compare(compare);
            }
        }
        walk_expr(self, expr);
    }
}

pub(crate) struct ParametricIsPass<'src> {
    source: &'src str,
    written: WrittenNames<'src>,
}

impl<'src> ParametricIsPass<'src> {
    pub(crate) fn new(source: &'src str, written: WrittenNames<'src>) -> Self {
        Self { source, written }
    }
}

impl TypeAwarePass for ParametricIsPass<'_> {
    fn lowering(&self) -> Option<super::ast_driver::Lowering> {
        Some(super::ast_driver::Lowering::ParametricIs)
    }

    /// the runtime probe is built from the checker's reading of the type it tests against,
    /// and the type is left out where the checker settles the test without it, so it writes
    /// these lowerings of the type as written itself — literals, the `None` of an optional,
    /// a `list[*]` and the emitted name of a `private` class among them. where the probe passes the
    /// type as written through, the lowerings inside pass through with it
    fn subsumes(&self) -> &'static [super::ast_driver::Lowering] {
        &[
            super::ast_driver::Lowering::AnonNamedTuple,
            super::ast_driver::Lowering::Callable,
            super::ast_driver::Lowering::ClassSubscript,
            super::ast_driver::Lowering::DynamicKeyword,
            super::ast_driver::Lowering::JustFloat,
            super::ast_driver::Lowering::KwSubscript,
            super::ast_driver::Lowering::LiteralType,
            super::ast_driver::Lowering::OptionalType,
            super::ast_driver::Lowering::RuntimeVariance,
            super::ast_driver::Lowering::TopStar,
            super::ast_driver::Lowering::TupleLiteralType,
            super::ast_driver::Lowering::TypeIs,
            super::ast_driver::Lowering::Typeof,
            super::ast_driver::Lowering::VisibilityRename,
        ]
    }

    fn run(&self, stmts: &[Stmt], types: &dyn TypeInfo, ctx: &mut PassContext) {
        let mut inner = ParametricIs {
            source: self.source,
            written: self.written,
            types,
            predicate_types: predicate_types(stmts, types),
            types_left_out: Vec::new(),
            edits: Vec::new(),
            runtimes: BTreeSet::new(),
        };
        for stmt in stmts {
            inner.visit_stmt(stmt);
        }
        // no version gate is needed here: the only lowering that spells a
        // *builtin* subscript at runtime is the reified-cell token equality
        // (`T == list[int]`), which is already restricted to 3.12+ by the
        // reified-generic requirement; a user-generic probe (`A[int]`) works
        // on any target
        for runtime in inner.runtimes {
            ctx.runtime.extend(runtime.helpers());
        }
        ctx.template_edits.extend(inner.edits);
    }
}

#[cfg(test)]
mod tests {
    use crate::{Config, transpile};
    use indoc::indoc;
    use ruff_python_ast::PythonVersion;

    fn out(input: &str) -> String {
        transpile(
            input,
            &Config {
                min_version: PythonVersion::PY313,
                ..Config::test_default()
            },
        )
        .unwrap()
    }

    #[test]
    fn a_builtin_collection_target_is_rejected() {
        // a list records nothing about its arguments, so the checker rejects the test, and
        // the lowering is the constant a rejected test is, whatever the value's type says
        for value in ["[1, 2]", "\"s\"", "list[object]()"] {
            let out = out(&format!("x = {value}\nprint(x is list[int])\n"));
            assert!(out.contains("print(False)"), "{value}: {out}");
        }
    }

    #[test]
    fn a_value_of_the_target_type_is_still_tested() {
        // `A[bool]` is an `A[int]` when `T` is covariant (`out T`), but the value's type is
        // the checker's claim, and the test is what checks it
        let out = out(indoc! {"
            class A[out T]:
                def __init__(self): ...
            def f(a: A[bool]) -> bool:
                return a is A[int]
        "});
        assert!(
            out.contains("return _parametric_is(a, A[int], (1,))"),
            "covariant A[bool] is probed: {out}"
        );
    }

    #[test]
    fn the_top_of_a_covariant_class_is_its_class() {
        // `A[object]` is what `A` on its own means, and every instance is one, whether or not
        // it recorded an argument
        let out = out(indoc! {"
            class A[out T]:
                def __init__(self): ...
            def f(a: object) -> bool:
                return a is A[object]
            def g(a: object):
                return a cast? A[object]
        "});
        assert!(out.contains("return isinstance(a, A)"), "{out}");
        assert!(out.contains("return _try_cast(a, A)"), "{out}");
    }

    #[test]
    fn covariant_dynamic_probes_with_variance() {
        // a dynamic value against a covariant target emits a probe whose
        // variance code (1) makes the runtime match respect `out T`
        let out = out(indoc! {"
            class A[out T]:
                def __init__(self): ...
            def f(a: object) -> bool:
                return a is A[int]
        "});
        assert!(
            out.contains("return _parametric_is(a, A[int], (1,))"),
            "covariant probe carries variance code 1: {out}"
        );
    }

    #[test]
    fn use_site_covariant_target_probes_covariantly() {
        // `A[out int]` projects an invariant `T` covariantly for this one
        // test, so the probe matches with code 1
        let out = out(indoc! {"
            class A[in out T]:
                def __init__(self): ...
            def f(a: A[*]) -> bool:
                return a is A[out int]
        "});
        assert!(
            out.contains("return _parametric_is(a, A[_by_out(int)], (1,))"),
            "use-site `out` probes covariantly: {out}"
        );
    }

    #[test]
    fn use_site_contravariant_target_probes_contravariantly() {
        let out = out(indoc! {"
            class S[in out T]:
                def __init__(self): ...
            def f(s: S[*]) -> bool:
                return s is S[in bool]
        "});
        assert!(
            out.contains("return _parametric_is(s, S[_by_in(bool)], (2,))"),
            "use-site `in` probes contravariantly: {out}"
        );
    }

    #[test]
    fn unprojected_invariant_target_probes_invariantly() {
        // the counterpart to the two above: without a projection an invariant
        // `T` keeps demanding an exact match
        let out = out(indoc! {"
            class A[in out T]:
                def __init__(self): ...
            def f(a: A[*]) -> bool:
                return a is A[int]
        "});
        assert!(
            out.contains("return _parametric_is(a, A[int], (0,))"),
            "no projection stays invariant: {out}"
        );
    }

    #[test]
    fn use_site_covariant_target_probes_its_projection() {
        // `A[bool]` is an `A[out int]`, and the probe asks the value with the projection the
        // target spells, so it agrees with assignability
        let out = out(indoc! {"
            class A[in out T]:
                def __init__(self): ...
            def f(a: A[bool]) -> bool:
                return a is A[out int]
        "});
        assert!(
            out.contains("return _parametric_is(a, A[_by_out(int)], (1,))"),
            "A[bool] is an A[out int]: {out}"
        );
    }

    #[test]
    fn use_site_variance_on_declared_covariant_target_is_a_no_op() {
        // a declared `out T` already covers what the projection could give
        let out = out(indoc! {"
            class A[out T]:
                def __init__(self): ...
            def f(a: object) -> bool:
                return a is A[out object]
        "});
        assert!(
            out.contains("return _parametric_is(a, A[_by_out(object)], (1,))"),
            "declared variance wins: {out}"
        );
    }

    #[test]
    fn reified_tuple_target_compares_each_cell() {
        // a `tuple[T, U]` value unifies against the tuple target position by
        // position — the `Tuple::Fixed` unify branch
        let out = out(indoc! {"
            def f[T, U](x: tuple[T, U]) -> bool:
                return x is tuple[int, str]
        "});
        assert!(
            out.contains("return (isinstance(x, tuple) and T == int and U == str)"),
            "tuple target compares each cell: {out}"
        );
    }

    #[test]
    fn nested_generic_value_unifies_recursively() {
        // `A[list[T]]` reaches `T` through two levels; the unify descends the
        // target structure to the cell
        let out = out(indoc! {"
            class A[T]:
                def get(self) -> T: ...
            def f[T](x: A[list[T]]) -> bool:
                return x is A[list[int]]
        "});
        assert!(
            out.contains("return (isinstance(x, A) and T == int)"),
            "nested value unifies to the inner cell: {out}"
        );
    }

    #[test]
    fn multi_param_probe_carries_a_variance_per_param() {
        // two invariant parameters → a two-entry variance tuple, exercising the
        // plural branch of the tuple spelling and the polyfill's per-arg loop
        let out = out(indoc! {"
            class Pair[K, V]:
                def __init__(self, k: K, v: V):
                    self.k: K = k
                    self.v: V = v
            def f(x: object) -> bool:
                return x is Pair[int, str]
        "});
        assert!(
            out.contains("return _parametric_is(x, Pair[int, str], (0, 0))"),
            "one variance code per parameter: {out}"
        );
    }

    #[test]
    fn an_unused_typevar_probes_with_code_three() {
        // a parameter nothing mentions matches either way, as an assignment does
        let out = out(indoc! {"
            class Box[T]:
                def __init__(self): ...
            def f(x: object) -> bool:
                return x is Box[int]
        "});
        assert!(
            out.contains("return _parametric_is(x, Box[int], (3,))"),
            "an unused parameter probes with code 3: {out}"
        );
    }

    #[test]
    fn a_privately_used_typevar_probes_with_code_three() {
        // a parameter only a private member mentions matches either way
        let out = out(indoc! {"
            class Box[T]:
                private x: T
                def __init__(self, x: T):
                    self.x = x
            def f(x: object) -> bool:
                return x is Box[int]
        "});
        assert!(
            out.contains("return _parametric_is(x, Box[int], (3,))"),
            "a privately used parameter probes with code 3: {out}"
        );
    }

    #[test]
    fn declared_contravariant_dynamic_probes_with_code_two() {
        // the counterpart to `covariant_dynamic_probes_with_variance` for a
        // declared `in T` — the probe carries variance code 2
        let out = out(indoc! {"
            class Sink[in T]:
                def __init__(self): ...
                def put(self, x: T) -> None: ...
            def f(x: object) -> bool:
                return x is Sink[int]
        "});
        assert!(
            out.contains("return _parametric_is(x, Sink[int], (2,))"),
            "declared contravariant probes with code 2: {out}"
        );
    }

    #[test]
    fn protocol_method_return_is_covariant() {
        // a method member is checkable too: its return type is checked
        // covariantly against the value method's reified return annotation. an
        // empty parameter list, then the return `(int, 1)`
        let out = out(indoc! {"
            from typing import Protocol
            class P[T](Protocol):
                def get(self) -> T: ...
            def f(x: object) -> bool:
                return x is P[int]
        "});
        assert!(
            out.contains("return _by_protocol_is(x, [(\"method\", \"get\", [], (int, 1))])"),
            "method return checked covariantly: {out}"
        );
        assert!(
            out.contains("def _by_method_matches"),
            "method-check runtime emitted: {out}"
        );
    }

    #[test]
    fn protocol_method_parameter_is_contravariant() {
        // a method parameter is checked contravariantly (`in out T` keeps `T`
        // invariant so the example is unambiguous); the method declares no
        // meaningful return, so `ret` is `None`
        let out = out(indoc! {"
            from typing import Protocol
            class A[in out T](Protocol):
                def f(self, other: T): ...
            def f(x: object) -> bool:
                return x is A[int]
        "});
        assert!(
            out.contains("return _by_protocol_is(x, [(\"method\", \"f\", [(int, 2)], None)])"),
            "method parameter checked contravariantly: {out}"
        );
    }

    #[test]
    fn protocol_literal_argument_spells_through_the_helper() {
        // `A[True]` specializes `T` to `Literal[True]`, which has no bare
        // runtime spelling — it is rebuilt by the check's own `_by_lit` helper,
        // so the member list needs no import of its own
        let out = out(indoc! {"
            from typing import Protocol
            class A[in out T](Protocol):
                a: T
            def f(x: object) -> bool:
                return x is A[True]
        "});
        assert!(
            out.contains("return _by_protocol_is(x, [(\"attr\", \"a\", _by_lit(True), 0)])"),
            "literal argument spelled through `_by_lit`: {out}"
        );
        assert!(
            out.contains("def _by_lit("),
            "the literal helper is emitted: {out}"
        );
    }

    #[test]
    fn protocol_int_literal_argument() {
        let out = out(indoc! {"
            from typing import Protocol
            class A[in out T](Protocol):
                a: T
            def f(x: object) -> bool:
                return x is A[3]
        "});
        assert!(
            out.contains("return _by_protocol_is(x, [(\"attr\", \"a\", _by_lit(3), 0)])"),
            "int literal argument: {out}"
        );
    }

    #[test]
    fn protocol_with_unspellable_member_becomes_false() {
        // a member whose specialized type has no runtime spelling (a callable
        // attribute) can't be checked, so the whole protocol falls back to the
        // erased-target error and the lowering is the constant it always is
        let out = out(indoc! {"
            from typing import Protocol
            from collections.abc import Callable
            class P[T](Protocol):
                cb: Callable[[T], T]
            def f(x: object) -> bool:
                return x is P[int]
        "});
        assert!(
            out.contains("def f(x: object) -> bool:\n    return False"),
            "protocol target is a constant: {out}"
        );
        assert!(
            !out.contains("_by_protocol_is"),
            "no structural check for an unspellable member: {out}"
        );
    }

    #[test]
    fn protocol_data_member_checks_reified_annotation() {
        // the headline case: a protocol whose members are all data members can
        // be checked structurally against the value's reified class annotations
        let out = out(indoc! {"
            from typing import Protocol
            class A[T](Protocol):
                a: T
            def f(x: object) -> bool:
                return x is A[int]
        "});
        assert!(
            out.contains("return _by_protocol_is(x, [(\"attr\", \"a\", int, 0)])"),
            "data-member protocol checks reified annotation: {out}"
        );
        assert!(
            out.contains("def _by_protocol_is(value, members):"),
            "structural-check runtime emitted: {out}"
        );
    }

    #[test]
    fn protocol_is_not_negates_structural_check() {
        let out = out(indoc! {"
            from typing import Protocol
            class A[T](Protocol):
                a: T
            def f(x: object) -> bool:
                return x is not A[bool]
        "});
        assert!(
            out.contains("return not _by_protocol_is(x, [(\"attr\", \"a\", bool, 0)])"),
            "is not negates the structural check: {out}"
        );
    }

    #[test]
    fn protocol_multiple_data_members() {
        let out = out(indoc! {"
            from typing import Protocol
            class A[T, U](Protocol):
                a: T
                b: U
            def f(x: object) -> bool:
                return x is A[int, str]
        "});
        assert!(
            out.contains(
                "return _by_protocol_is(x, [(\"attr\", \"a\", int, 0), (\"attr\", \"b\", str, 0)])"
            ),
            "each data member is checked: {out}"
        );
    }

    #[test]
    fn protocol_nested_generic_member_spells_specialized_type() {
        let out = out(indoc! {"
            from typing import Protocol
            class A[T](Protocol):
                a: list[T]
            def f(x: object) -> bool:
                return x is A[int]
        "});
        assert!(
            out.contains("return _by_protocol_is(x, [(\"attr\", \"a\", list[int], 0)])"),
            "member type is spelled with the specialization applied: {out}"
        );
    }

    #[test]
    fn protocol_readonly_property_member_is_covariant() {
        // a read-only property member is covariant, so the value's annotation
        // need only be a subtype (variance code 1)
        let out = out(indoc! {"
            from typing import Protocol
            class A[T](Protocol):
                @property
                def a(self) -> T: ...
            def f(x: object) -> bool:
                return x is A[int]
        "});
        assert!(
            out.contains("return _by_protocol_is(x, [(\"attr\", \"a\", int, 1)])"),
            "read-only property member is covariant: {out}"
        );
    }

    #[test]
    fn protocol_concrete_value_is_checked_structurally() {
        // a value whose static type has the members is checked all the same: the type is the
        // checker's claim, and the test is what checks it
        let out = out(indoc! {"
            from typing import Protocol
            class A[T](Protocol):
                a: T
            class C:
                a: bool
            def f(c: C) -> bool:
                return c is A[bool]
        "});
        assert!(
            out.contains("return _by_protocol_is(c, [(\"attr\", \"a\", bool, 0)])"),
            "the value is checked against the protocol: {out}"
        );
    }

    #[test]
    fn implicit_alias_target_probes_like_the_specialization() {
        // `X = A[int]` binds `X` to the specialization itself, so `y is X`
        // resolves exactly as `y is A[int]` would — and is written back out
        // that way, which is what the runtime probe needs to unwind
        let out = out(indoc! {"
            class A[T]:
                def __init__(self, v: T):
                    self.v: list[T] = [v]
            X = A[int]
            def f(y: object) -> bool:
                return y is X
        "});
        assert!(
            out.contains("return _parametric_is(y, A[int], (0,))"),
            "alias name probes against the specialization it binds: {out}"
        );
    }

    #[test]
    fn implicit_alias_builtin_target_is_rejected() {
        // an alias to a builtin specialization is rejected just like the direct form
        let out = out(indoc! {"
            X = list[int]
            def f(y: object) -> bool:
                return y is X
        "});
        assert!(
            out.contains("def f(y: object) -> bool:\n    return False"),
            "alias to a builtin is rejected: {out}"
        );
    }

    #[test]
    fn pep695_type_alias_target_probes_through_value() {
        // `type W = A[int]` evaluates to a `TypeAliasType`, which `isinstance`
        // would refuse — so the specialization it stands for is written out
        // instead of the name
        let out = out(indoc! {"
            class A[T]:
                def __init__(self, v: T):
                    self.v: list[T] = [v]
            type W = A[int]
            def f(y: object) -> bool:
                return y is W
        "});
        assert!(
            out.contains("return _parametric_is(y, A[int], (0,))"),
            "type alias probes against its value: {out}"
        );
    }

    #[test]
    fn bare_class_name_still_lowers_to_isinstance() {
        // a non-generic name target is not a specialization; it keeps the
        // ordinary isinstance lowering that identity_swap used to own
        let out = out(indoc! {"
            def f(y: object) -> bool:
                return y is int
        "});
        assert!(
            out.contains("return isinstance(y, int)"),
            "bare class → isinstance: {out}"
        );
    }

    #[test]
    fn union_of_plain_classes_ors_isinstance() {
        // a union target is the disjunction of its arms — never a runtime
        // `isinstance(a, X | Y)`, which fails on a parameterized arm and even on
        // plain classes before python 3.10
        let out = out(indoc! {"
            def f(a: object) -> bool:
                return a is int | str
        "});
        assert!(
            out.contains("return (isinstance(a, int) or isinstance(a, str))"),
            "plain union ORs isinstance per arm: {out}"
        );
    }

    #[test]
    fn union_mixes_probe_and_isinstance_per_arm() {
        let out = out(indoc! {"
            class A[T]:
                def __init__(self, v: T):
                    self.v: list[T] = [v]
            def f(a: object) -> bool:
                return a is A[int] | str
        "});
        assert!(
            out.contains("return (_parametric_is(a, A[int], (0,)) or isinstance(a, str))"),
            "each arm lowered by its own kind: {out}"
        );
    }

    #[test]
    fn union_negation_wraps_the_disjunction() {
        let out = out(indoc! {"
            def f(a: object) -> bool:
                return a is not int | str
        "});
        assert!(
            out.contains("return not (isinstance(a, int) or isinstance(a, str))"),
            "`is not` negates the whole disjunction: {out}"
        );
    }

    #[test]
    fn union_three_arms() {
        let out = out(indoc! {"
            def f(a: object) -> bool:
                return a is int | str | bytes
        "});
        assert!(
            out.contains(
                "return (isinstance(a, int) or isinstance(a, str) or isinstance(a, bytes))"
            ),
            "a flat chain of arms: {out}"
        );
    }

    #[test]
    fn union_none_arm_is_an_identity_check() {
        // `X | None` (an optional) tests the `None` arm by identity — `None` is
        // a value, so `isinstance(a, None)` would be a runtime `TypeError`
        let out = out(indoc! {"
            def f(a: object) -> bool:
                return a is int | None
        "});
        assert!(
            out.contains("return (isinstance(a, int) or a is None)"),
            "None arm is an identity check: {out}"
        );
    }

    /// a literal's class guard names the builtin class the value has, which a module that
    /// binds the class's name for itself has read under a name of its own
    #[test]
    fn a_literal_guard_reads_the_builtin_class_the_module_shadows() {
        let out = out(indoc! {"
            class str:
                pass

            def f(a: object) -> bool:
                return a is \"x\"
        "});
        assert!(
            out.contains("from builtins import str as _str")
                && out.contains("return (type(a) is _str and a == \"x\")"),
            "{out}"
        );
    }

    /// a narrowing predicate written as the type tested against is a type, not a test of its
    /// own, wherever it is in that type: what a predicate returns is a `bool`
    #[test]
    fn a_predicate_tested_against_is_no_test() {
        for (test, written) in [
            ("fn(1) is (x is int)", "print((isinstance(fn(1), bool)))"),
            (
                "fn(1) is not (x is int)",
                "print((not isinstance(fn(1), bool)))",
            ),
            ("fn(1) is list[(x is int)]", "print((fn(1), False)[1])"),
            (
                "fn(1) is ((x is int) | None)",
                "print(((lambda _by_is_value: (isinstance(_by_is_value, bool) or _by_is_value is None))(fn(1))))",
            ),
            (
                "fn(1) is (n: (x is int), m: int)",
                "print((fn(1), False)[1])",
            ),
        ] {
            let out = out(&format!(
                "def fn(x: object) -> x is int:\n    return isinstance(x, int)\nprint({test})\n"
            ));
            assert!(out.contains(written), "{test}: {out}");
        }
    }

    /// a test in a type the test is written without is written nowhere
    #[test]
    fn a_test_in_a_type_left_out_is_left_out() {
        let out = out("def f(v: object) -> bool:\n    return v is typeof (1 is int)\n");
        assert!(
            out.contains("return (type(v) is bool and v == True)"),
            "{out}"
        );
    }

    #[test]
    fn an_optional_target_tests_for_none_too() {
        // `int?` is the union `int | None`, so it lowers as that union does — its
        // `?` is part of the target, not an operator over the comparison
        let out = out(indoc! {"
            def f(a: object) -> bool:
                return a is int?

            def g(a: object) -> bool:
                return a is not int?
        "});
        assert!(
            out.contains("return (isinstance(a, int) or a is None)"),
            "the optional's None is tested too: {out}"
        );
        assert!(
            out.contains("return not (isinstance(a, int) or a is None)"),
            "`is not` negates the whole union: {out}"
        );
    }

    #[test]
    fn an_optional_target_needs_no_union_operator_below_310() {
        let out = transpile(
            indoc! {"
                class A: ...
                class B: ...

                def f(a: object) -> bool:
                    return a is (A | B)?
            "},
            &Config {
                min_version: PythonVersion::PY39,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            out.contains("return (isinstance(a, A) or isinstance(a, B) or a is None)"),
            "each arm is tested on its own: {out}"
        );
    }

    #[test]
    fn union_effectful_lhs_binds_once_via_lambda() {
        // an effectful lhs must be evaluated exactly once across the arms, so it
        // is bound to a lambda parameter rather than referenced per arm
        let out = out(indoc! {"
            def g() -> object:
                return 1
            def f() -> bool:
                return g() is int | str
        "});
        assert!(
            out.contains(
                "return (lambda _by_is_value: (isinstance(_by_is_value, int) or \
                 isinstance(_by_is_value, str)))(g())"
            ),
            "effectful lhs bound once: {out}"
        );
    }

    #[test]
    fn effectful_lhs_preserved_in_a_constant() {
        // a rejected test lowers to a constant, and the value it was given still runs
        let out = out(indoc! {"
            def g() -> list[int]:
                return [1]
            print(g() is list[int])
        "});
        assert!(
            out.contains("print((g(), False)[1])"),
            "side effects must survive the constant: {out}"
        );
    }

    #[test]
    fn bare_typevar_compares_reified_cell() {
        let out = out(indoc! {"
            def f[T](x: T) -> bool:
                return x is list[int]
        "});
        assert!(
            out.contains("return (T == list[int])"),
            "bare typevar compares whole alias: {out}"
        );
        assert!(
            out.contains("@generic  # basedpython: reified"),
            "the parametric test must reify T: {out}"
        );
    }

    #[test]
    fn structural_typevar_unifies() {
        let out = out(indoc! {"
            def f[T](x: list[T]) -> bool:
                return x is list[int]
        "});
        assert!(
            out.contains("return (isinstance(x, list) and T == int)"),
            "list[T] vs list[int] unifies to T == int: {out}"
        );
    }

    #[test]
    fn is_not_negates() {
        let out = out(indoc! {"
            def f[T](x: T) -> bool:
                return x is not list[int]
        "});
        assert!(
            out.contains("return not (T == list[int])"),
            "is not negates the token check: {out}"
        );
    }

    #[test]
    fn dynamic_value_against_user_generic_probes_orig_class() {
        // a user-defined generic's instances carry `__orig_class__`, so a
        // dynamic value against it is a valid runtime probe
        let out = out(indoc! {"
            class A[T]:
                def __init__(self, t: T): ...
            def f(x) -> bool:
                return x is A[int]
        "});
        assert!(
            out.contains("return _parametric_is(x, A[int], ("),
            "dynamic lhs against a user generic probes __orig_class__: {out}"
        );
        assert!(
            out.contains("def _parametric_is(value, alias, variances):"),
            "probe polyfill emitted: {out}"
        );
    }

    #[test]
    fn dynamic_value_against_builtin_is_rejected() {
        // a concrete subclass that fixes the arguments (`class B(list[int])`) records them,
        // but a bare list doesn't, and would answer `False` though it may be a `list[int]`
        for target in ["list[int]", "dict[str, int]"] {
            let out = out(&format!("def f(x) -> bool:\n    return x is {target}\n"));
            assert!(
                out.contains("def f(x) -> bool:\n    return False"),
                "{target}: {out}"
            );
        }
    }

    #[test]
    fn builtin_union_compares_the_reified_cell() {
        // a union of builtin specializations is not probeable — the arms are
        // the same C-level `list` and a bare list answers False for every one.
        // the parameter is given a reified type parameter instead (see
        // [`erased_union`](super::super::erased_union)), so the test compares
        // the cell the call site supplied rather than interrogating the value
        let out = out(indoc! {"
            def f(x: list[int] | list[str]) -> bool:
                return x is list[int]
        "});
        assert!(
            out.contains("return (isinstance(x, list) and __by_erased_0 == int)"),
            "builtin union compares the reified cell: {out}"
        );
    }

    #[test]
    fn user_generic_union_probes_orig_class() {
        // a user generic carries `__orig_class__`, so a union against it is
        // soundly discriminated per arm by the probe (an invariant field
        // keeps ty from collapsing the union)
        let out = out(indoc! {"
            class A[T]:
                def __init__(self, t: T):
                    self.v: list[T] = [t]
            def f(x: A[int] | A[str]) -> bool:
                return x is A[int]
        "});
        assert!(
            out.contains("return _parametric_is(x, A[int], (0,))"),
            "user-generic union probes __orig_class__ with invariant T: {out}"
        );
    }

    #[test]
    fn a_target_outside_the_union_compares_the_cell() {
        // no arm matches `list[bytes]`, which the checker reports, and the cell the call
        // supplied answers it all the same
        let out = out(indoc! {"
            def f(x: list[int] | list[str]) -> bool:
                return x is list[bytes]
        "});
        assert!(
            out.contains("return (isinstance(x, list) and __by_erased_0 == bytes)"),
            "a target outside the union compares the cell: {out}"
        );
    }

    #[test]
    fn a_subscript_of_a_value_keeps_the_plain_instance_check() {
        // `pair[0]` is not something a type expression can say, so the checker
        // reports it and the lowering keeps the `isinstance` the source wrote
        let out = out(indoc! {"
            class A: ...
            pair = (A, A)
            x = A()
            print(x is pair[0])
        "});
        assert!(
            out.contains("print(isinstance(x, pair[0]))"),
            "non-alias subscript rhs is a plain isinstance: {out}"
        );
    }

    #[test]
    fn identity_operator_untouched() {
        // `===` keeps python identity semantics even against an alias
        let out = out(indoc! {"
            xs = [1]
            print(xs === list[int])
        "});
        assert!(
            out.contains("print(xs is list[int])"),
            "=== stays identity: {out}"
        );
    }

    #[test]
    fn range_rhs_checks_class_and_ends() {
        let out = out(indoc! {"
            from _basedpython_extensions import LiteralRange

            def f(x: object) -> None:
                print(x is LiteralRange[0, 10])
                print(x is LiteralRange[None, 9])
        "});
        assert!(
            out.contains("print((type(x) is int and 0 <= x <= 9))"),
            "a closed range compares both ends: {out}"
        );
        assert!(
            out.contains("print((type(x) is int and x <= 8))"),
            "an open end is left out: {out}"
        );
    }

    #[test]
    fn stdlib_enum_member_rhs_keeps_identity() {
        // `Color.RED` names the type `Literal[Color.RED]`, which holds exactly
        // one object — so the test is identity, and `isinstance(x, Color.RED)`
        // (a runtime `TypeError`) is never emitted
        let out = out(indoc! {"
            from enum import Enum

            class Color(Enum):
                RED = 1
                GREEN = 2

            def f(c: Color) -> None:
                print(c is Color.RED)
                print(c is not Color.GREEN)
        "});
        assert!(
            out.contains("print(c is Color.RED)"),
            "enum member rhs is an identity check: {out}"
        );
        assert!(
            out.contains("print(c is not Color.GREEN)"),
            "enum member rhs is an identity check under `is not`: {out}"
        );
    }

    #[test]
    fn a_sentinel_rhs_keeps_identity() {
        // `MISSING` names the type holding exactly the sentinel, which is not a class, so
        // `isinstance(x, MISSING)` would be a runtime `TypeError`
        let out = out(indoc! {"
            sentinel MISSING

            def f(x: int | MISSING) -> None:
                print(x is MISSING)
                print(x is not MISSING)
        "});
        assert!(
            out.contains("print(x is MISSING)"),
            "sentinel rhs is an identity check: {out}"
        );
        assert!(
            out.contains("print(x is not MISSING)"),
            "sentinel rhs is an identity check under `is not`: {out}"
        );
    }

    #[test]
    fn union_sentinel_arm_is_an_identity_check() {
        let out = out(indoc! {"
            sentinel MISSING

            def f(x: object) -> bool:
                return x is int | MISSING
        "});
        assert!(
            out.contains("return (isinstance(x, int) or x is MISSING)"),
            "sentinel arm is an identity check: {out}"
        );
    }

    #[test]
    fn an_alias_to_the_enum_still_reaches_the_variant() {
        // the target is decided from the *type* it names, so a binding standing
        // in for the enum reaches the same variant. a match on the written name
        // would miss this one and emit `isinstance` against a singleton
        let out = out(indoc! {"
            enum class Shape:
                case Circle(radius: float)
                case Point

            S = Shape

            def f(s: Shape) -> bool:
                return s is S.Point
        "});
        assert!(
            out.contains("return s is S.Point"),
            "an aliased enum's unit variant is still an identity check: {out}"
        );
    }

    #[test]
    fn a_binding_shadowing_the_enum_names_what_it_holds() {
        // the same rule the other way: `Shape` here is the local class, whose
        // `Point` is an ordinary class and therefore an instance check
        let out = out(indoc! {"
            enum class Shape:
                case Circle(radius: float)
                case Point

            class Other:
                class Point: pass

            def f(x: object) -> bool:
                Shape = Other
                return x is Shape.Point
        "});
        assert!(
            out.contains("return isinstance(x, Shape.Point)"),
            "a shadowed name names what the binding holds: {out}"
        );
    }

    #[test]
    fn a_literal_target_keeps_the_source_spelling() {
        // the source already wrote a literal that is valid where it sits —
        // rebuilding one would pick its own quote character, which a python
        // before 3.12 forbids reusing inside an f-string
        let out = out(indoc! {"
            def f(x: object) -> str:
                return f\"{x is 'q'}\"
        "});
        assert!(
            out.contains("x == 'q'"),
            "the literal is re-emitted as written: {out}"
        );
    }

    #[test]
    fn an_effectful_value_is_evaluated_once_for_a_literal_target() {
        // the equality check mentions the value twice — once for the class
        // guard — so an effectful operand is bound rather than repeated
        let out = out(indoc! {"
            def g() -> object:
                return 1

            def f() -> bool:
                return g() is 1
        "});
        assert_eq!(out.matches("g()").count(), 2, "single evaluation:\n{out}");
    }

    #[test]
    fn a_pattern_target_escapes_what_the_source_cannot_carry() {
        // a control character has no raw spelling in python source — CPython
        // refuses a file containing a NUL outright — so the regex carries its
        // escape instead
        let out = out(indoc! {"
            def f(s: str) -> bool:
                return s is f\"a\\x00b{int}\"
        "});
        assert!(
            out.contains("\\\\x00") || out.contains("a\\\\x00b"),
            "the pattern escapes the control character: {out}"
        );
        assert!(!out.contains('\0'), "no raw NUL reaches the output: {out}");
    }

    #[test]
    fn caseless_based_variant_rhs_keeps_identity() {
        // the repro: a payload-less based-enum variant is a singleton instance
        let out = out(indoc! {"
            enum class Genre:
                case A, B

            def f(g: Genre) -> None:
                print(g is not Genre.B)
        "});
        assert!(
            out.contains("print(g is not Genre.B)"),
            "caseless variant rhs is an identity check: {out}"
        );
    }

    #[test]
    fn payload_variant_class_rhs_lowers_but_unit_variant_kept() {
        // a payload variant resolves to a *class* (→ isinstance); a unit
        // variant in the same enum is a singleton instance (→ kept)
        let out = out(indoc! {"
            enum class Shape:
                case Circle(radius: float)
                case Point

            def f(c: Shape) -> None:
                print(c is Shape.Circle)
                print(c is not Shape.Point)
        "});
        assert!(
            out.contains("print(isinstance(c, _Shape_Circle))"),
            "payload variant rhs is a class and lowers to isinstance: {out}"
        );
        assert!(
            out.contains("print(c is not Shape.Point)"),
            "unit variant rhs is a singleton instance and keeps identity: {out}"
        );
    }
}
