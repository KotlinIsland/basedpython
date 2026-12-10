//! Lowering for the `cast`, `cast!` and `cast?` infix operators.
//!
//! All three parse as an `ExprCall` whose `func` is a synthetic `Name("cast")`
//! and whose `arguments` are `[type, value]`; the [`CastKind`] distinguishes
//! them:
//!
//! - **[`CastKind::Static`]** — `<value> cast <type>`, a purely static
//!   reinterpretation with no runtime residue, lowered to `typing.cast(type,
//!   value)`. ty only accepts it when the value already is the target, so
//!   there is nothing left to verify.
//! - **[`CastKind::Checked`]** — `<value> cast! <type>`. Verifies the value at
//!   runtime and raises a `TypeError` on a mismatch, so `"1" cast! int` errors.
//!   Its type is `type`.
//! - **[`CastKind::Try`]** — `<value> cast? <type>`, the *safe* cast: it yields
//!   the value when the check holds and `None` otherwise, so its type is
//!   `type | None`.
//!
//! Each is rewritten to a helper call (or plain `cast` when there is nothing to
//! check). The value is a [`Fragment::Operand`] passthrough, so lowerings inside it
//! still compose and it is evaluated exactly once.
//!
//! How a *checked* form validates is decided by the **same engine that decides
//! `x is T`** — [`build_predicate`], via [`TypeInfo::parametric_is_plan`]. The
//! two forms ask one question (does this value satisfy this type at runtime)
//! over the same kind of expression, and differ in one parameter:
//!
//! - [`ProbeStrictness::Lenient`], because a cast is an assertion: arguments the
//!   runtime cannot see are not held against the value, keeping
//!   `[1, 2] cast! list[int]` legal. An `is`-test is strict — a `True` narrows,
//!   so it must be earned.
//!
//! Everything else follows from the shared plan: a reified type parameter
//! compares its runtime cell (`def f[T](x: list[T])` casting to `list[int]`
//! lowers to `T == int`), a user generic probes `__orig_class__`, a protocol is
//! checked structurally, and a union is the disjunction of its arms, each
//! lowered by its own kind. Such a target lowers to `_checked_cast_pred(value,
//! lambda …)` so the value is evaluated once and the predicate can reference it.
//!
//! A target with **no parametric claim** keeps the compact shallow form
//! (`_checked_cast(v, (int, str))`), and one the engine cannot check at all
//! degrades to `typing.cast` and is reported by ty's `erased-cast-argument`.
//!
//! The unchecked `typing.cast` keeps the exact written type (it never reaches
//! `isinstance`).

use std::collections::BTreeSet;

use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{CastKind, Expr, Stmt};
use ruff_text_size::{Ranged, TextRange};

use super::ast_driver::{Fragment, PassContext, TypeAwarePass};
use super::operand::Operand;
use super::parametric_is::{
    Place, PredicateRuntime, ProbeStrictness, build_predicate, int_range_test,
};
use super::quotes::WrittenQuotes;
use super::repeated_underscore::WrittenNames;
use crate::functions::FunctionRecord;
use crate::type_info::{CastCheck, SoundnessCheck, TypeInfo};

/// the lambda parameter a predicate-form cast binds its value to, so the value
/// is evaluated exactly once and the predicate can reference it
const CAST_VALUE_PARAM: &str = "_by_cast_value";

/// the runtime helper a cast occurrence lowers to
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Helper {
    /// `_checked_cast(value, target)` — shallow `isinstance`, raises on mismatch
    Checked,
    /// `_try_cast(value, target)` — shallow `isinstance`, yields `None`
    Try,
    /// `_checked_cast_pred(value, pred)` — shared parametric predicate, raises
    CheckedPredicate,
    /// `_try_cast_pred(value, pred)` — shared parametric predicate, yields `None`
    TryPredicate,
    /// `cast(type, value)` — unchecked `typing.cast`
    TypingCast,
}

impl Helper {
    /// whether this helper yields `None` on mismatch (the `cast?` family) rather
    /// than raising (the `cast!` family)
    fn is_yielding(self) -> bool {
        matches!(self, Self::Try | Self::TryPredicate)
    }

    /// the predicate-taking variant of this raising/yielding pair
    fn as_predicate(self) -> Self {
        if self.is_yielding() {
            Self::TryPredicate
        } else {
            Self::CheckedPredicate
        }
    }

    /// the call this form opens, `typing.cast` written as `cast`
    fn open_call(self, cast: &str) -> String {
        match self {
            Self::Checked => "_checked_cast(".to_owned(),
            Self::Try => "_try_cast(".to_owned(),
            Self::CheckedPredicate => "_checked_cast_pred(".to_owned(),
            Self::TryPredicate => "_try_cast_pred(".to_owned(),
            Self::TypingCast => format!("{cast}("),
        }
    }

    /// the preamble this helper's call needs
    /// the runtime helper this form calls, or `None` for the one form that
    /// calls nothing of ours — `typing.cast`, which is an import
    fn runtime(self) -> Option<crate::runtime::Helper> {
        match self {
            Self::Checked => Some(crate::runtime::CHECKED_CAST),
            Self::Try => Some(crate::runtime::TRY_CAST),
            Self::CheckedPredicate => Some(crate::runtime::CHECKED_CAST_PRED),
            Self::TryPredicate => Some(crate::runtime::TRY_CAST_PRED),
            Self::TypingCast => None,
        }
    }
}

struct CastLower<'a> {
    types: &'a dyn TypeInfo,
    written: WrittenNames<'a>,
    /// where a `typing.cast` target that names something not bound there is written as a
    /// string
    quotes: &'a WrittenQuotes,
    /// the name `typing.cast` is written under
    cast: String,
    edits: Vec<(TextRange, Vec<Fragment>)>,
    used: BTreeSet<Helper>,
    /// the runtime helpers the emitted predicates call
    runtimes: BTreeSet<PredicateRuntime>,
}

impl<'a> CastLower<'a> {
    fn new(types: &'a dyn TypeInfo, written: WrittenNames<'a>, quotes: &'a WrittenQuotes) -> Self {
        Self {
            types,
            written,
            quotes,
            cast: written.imported("typing", "cast"),
            edits: Vec::new(),
            used: BTreeSet::new(),
            runtimes: BTreeSet::new(),
        }
    }

    /// the call arguments after the value, and the helper they belong to.
    ///
    /// a target the shared parametric engine can decide — a reified-cell
    /// comparison, an `__orig_class__` probe, a structural protocol check, or a
    /// union mixing those — becomes a predicate lambda built by exactly the code
    /// that builds an `is`-test. anything with no parametric claim keeps the
    /// compact shallow `isinstance` target ty derives (`list[object]` → `list`,
    /// `int | str` → `(int, str)`), since a bare `isinstance(v, list[object])`
    /// is itself a runtime error
    fn target(
        &mut self,
        value_arg: &Expr,
        type_arg: &Expr,
        helper: Helper,
    ) -> (Helper, Vec<Fragment>) {
        let value_ref = |_: Place| Fragment::Lit(CAST_VALUE_PARAM.to_owned());
        let (predicate, needs) = build_predicate(
            self.types,
            self.written,
            &value_ref,
            value_arg,
            type_arg,
            ProbeStrictness::Lenient,
        );
        if !needs.all_plain && !needs.erased {
            self.runtimes.extend(PredicateRuntime::used(&needs));
            let mut fragments = vec![
                Fragment::Function("lambda".to_owned(), FunctionRecord::Helper),
                Fragment::Lit(format!(" {CAST_VALUE_PARAM}: ")),
            ];
            fragments.extend(predicate);
            return (helper.as_predicate(), fragments);
        }
        // no parametric claim (or none that can be checked): the shallow
        // `isinstance` target, or the written type when ty offers no faithful one
        match self.types.cast_check_plan(type_arg) {
            Some(CastCheck::Kind(SoundnessCheck::Isinstance(target))) => (
                helper,
                vec![Fragment::Lit(self.written.spelled(&target.spelling()))],
            ),
            // a `Literal` is a set of values, not a class: `isinstance` against
            // one raises, and testing the values' class would accept every other
            // value of it. the check is membership
            Some(CastCheck::Members(members)) => {
                let mut fragments = vec![
                    Fragment::Function("lambda".to_owned(), FunctionRecord::Helper),
                    Fragment::Lit(format!(" {CAST_VALUE_PARAM}: ")),
                ];
                let mut tests = Vec::new();
                if !members.values.is_empty() {
                    tests.push(vec![
                        Fragment::Lit(format!("{CAST_VALUE_PARAM} in ")),
                        Fragment::Code(format!(
                            "({}{})",
                            members.values.join(", "),
                            if members.values.len() == 1 { "," } else { "" },
                        )),
                    ]);
                }
                for &(lower, upper) in &members.int_ranges {
                    tests.push(int_range_test(self.written, &value_ref, lower, upper));
                }
                for (index, test) in tests.into_iter().enumerate() {
                    if index > 0 {
                        fragments.push(Fragment::Lit(" or ".to_owned()));
                    }
                    fragments.extend(test);
                }
                (helper.as_predicate(), fragments)
            }
            _ => (helper, vec![Fragment::Operand(Operand::element(type_arg))]),
        }
    }

    fn emit(&mut self, whole: TextRange, type_arg: &Expr, value_arg: &Expr, helper: Helper) {
        let value = Fragment::Operand(Operand::element(value_arg));
        // unchecked `typing.cast(type, value)` keeps the exact written type (it
        // never reaches `isinstance`) and takes the type first
        //
        // `typing.cast` never reads its type, but python evaluates it all the same, so a
        // type naming something that does not hold there the binding the checker resolved —
        // a class imported only under `if TYPE_CHECKING:`, or declared further on — is
        // written as a string, as python's own spelling of such a cast is
        let (helper, first, rest) = if helper == Helper::TypingCast {
            let first = if self.types.reads_names_bound_where_written(type_arg) {
                vec![Fragment::Operand(Operand::element(type_arg))]
            } else {
                vec![self.quotes.quote_span(type_arg.range())]
            };
            (helper, first, vec![value])
        } else {
            let (helper, rest) = self.target(value_arg, type_arg, helper);
            (helper, vec![value], rest)
        };

        self.used.insert(helper);
        let mut fragments = vec![Fragment::Lit(helper.open_call(&self.cast))];
        fragments.extend(first);
        fragments.push(Fragment::Lit(", ".to_owned()));
        fragments.extend(rest);
        fragments.push(Fragment::Lit(")".to_owned()));
        self.edits.push((whole, fragments));
    }
}

impl<'ast> Visitor<'ast> for CastLower<'_> {
    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &'ast Expr) {
        if let Expr::Call(call) = expr
            && let Some(cast_kind) = call.cast_kind
            && let [type_arg, value_arg] = &*call.arguments.args
        {
            // a statically-proven upcast needs no runtime check — the probe
            // would always pass, and for a subscripted protocol or builtin
            // target it cannot even run — so it degrades to a plain
            // `typing.cast`, exactly as the static `cast` does. a
            // method-bearing protocol target has no faithful runtime check at
            // all, so it degrades the same way rather than emit an `isinstance`
            // against the protocol (a runtime error)
            let redundant = self.types.cast_is_redundant(value_arg, type_arg)
                || self.types.cast_target_is_unverifiable(type_arg);
            let helper = match cast_kind {
                _ if redundant => Helper::TypingCast,
                CastKind::Static => Helper::TypingCast,
                CastKind::Checked => Helper::Checked,
                CastKind::Try => Helper::Try,
            };
            self.emit(expr.range(), type_arg, value_arg, helper);
        }
        walk_expr(self, expr);
    }
}

pub(crate) struct CheckedCastPass<'src> {
    pub(crate) written: WrittenNames<'src>,
    pub(crate) quotes: &'src WrittenQuotes,
}

impl TypeAwarePass for CheckedCastPass<'_> {
    /// a checked cast builds its runtime check from the checker's reading of the type it
    /// checks against, and leaves the type out where the checker settles the check without
    /// it (an operand whose type cannot hold the target), so it writes these lowerings of the
    /// type as written itself. where it falls back to the type as written, the lowerings
    /// inside pass through with it. the emitted name of a `private` class is included
    fn subsumes(&self) -> &'static [super::ast_driver::Lowering] {
        &[
            super::ast_driver::Lowering::AnonNamedTuple,
            super::ast_driver::Lowering::Callable,
            super::ast_driver::Lowering::DynamicKeyword,
            super::ast_driver::Lowering::FloatConst,
            super::ast_driver::Lowering::JustFloat,
            super::ast_driver::Lowering::KwSubscript,
            super::ast_driver::Lowering::LiteralString,
            super::ast_driver::Lowering::LiteralType,
            super::ast_driver::Lowering::OptionalType,
            super::ast_driver::Lowering::ProtocolType,
            super::ast_driver::Lowering::SymbolicTypeOp,
            super::ast_driver::Lowering::TemplateType,
            super::ast_driver::Lowering::TupleLiteralType,
            super::ast_driver::Lowering::TypedDictLiteral,
            super::ast_driver::Lowering::Typeof,
            super::ast_driver::Lowering::VisibilityRename,
        ]
    }

    fn run(&self, stmts: &[Stmt], types: &dyn TypeInfo, ctx: &mut PassContext) {
        let mut inner = CastLower::new(types, self.written, self.quotes);
        for stmt in stmts {
            inner.visit_stmt(stmt);
        }
        if inner.edits.is_empty() {
            return;
        }
        // `_parametric_is` / `_by_protocol_is` must precede the predicates that
        // call them
        for runtime in inner.runtimes {
            ctx.runtime.extend(runtime.helpers());
        }
        for helper in &inner.used {
            match helper.runtime() {
                Some(name) => {
                    ctx.runtime.insert(name);
                }
                None => ctx
                    .required_imports
                    .push(self.written.import_from("typing", &["cast"])),
            }
        }
        ctx.template_edits.extend(inner.edits);
    }
}

#[cfg(test)]
mod tests {
    use crate::{Config, transpile};
    use ruff_python_ast::PythonVersion;

    fn check(input: &str) -> String {
        transpile(input, &Config::test_default()).unwrap()
    }

    #[test]
    fn bang_cast_is_checked() {
        let out = check("def f(a: object):\n    b = a cast! int\n");
        assert!(out.contains("b = _checked_cast(a, int)"), "got:\n{out}");
        assert!(
            out.contains("raise TypeError"),
            "strict helper injected:\n{out}"
        );
    }

    /// the plain `cast` is a static reinterpretation — ty only accepts it where
    /// the value already is the target, so it has no runtime residue at all
    #[test]
    fn static_cast_is_typing_cast() {
        let out = check("def f(a: int):\n    b = a cast object\n");
        assert!(out.contains("b = cast(object, a)"), "got:\n{out}");
        assert!(
            out.contains("from typing import cast"),
            "import injected:\n{out}"
        );
        assert!(!out.contains("_checked_cast"), "got:\n{out}");
    }

    #[test]
    fn try_cast_returns_none() {
        let out = check("def f(a: object):\n    b = a cast? int\n");
        assert!(out.contains("b = _try_cast(a, int)"), "got:\n{out}");
        assert!(out.contains("def _try_cast"), "got:\n{out}");
    }

    /// below 3.10 a union written with `|` is lowered to `Union[...]` wherever python evaluates
    /// it, a cast target among them. a target the cast checks is written as the check, which
    /// stands for the whole union, and one it keeps passes the lowered union through
    #[test]
    fn a_union_target_below_3_10() {
        let config = Config {
            min_version: PythonVersion::PY39,
            ..Config::test_default()
        };
        let out = transpile(
            indoc::indoc! {"
                from typing import Protocol

                class Get[T](Protocol):
                    def get(self) -> T: ...

                def f(a: object):
                    b = a cast? list[int] | str
                    c = a cast? Get[int] | str
                    d = a cast! int | str
            "},
            &config,
        )
        .unwrap();
        for check in [
            "b = _try_cast_pred(a, lambda _by_cast_value: ",
            "c = _try_cast_pred(a, lambda _by_cast_value: ",
        ] {
            assert!(out.contains(check), "got:\n{out}");
        }
        assert!(
            out.contains("d = _checked_cast(a, (int, str))"),
            "got:\n{out}"
        );
    }

    #[test]
    fn checked_cast_to_union() {
        let out = check("def f(a: object):\n    b = a cast! int | str\n");
        assert!(
            out.contains("b = _checked_cast(a, (int, str))"),
            "got:\n{out}"
        );
    }

    #[test]
    fn try_cast_to_union() {
        let out = check("def f(a: object):\n    b = a cast? int | str\n");
        assert!(out.contains("b = _try_cast(a, (int, str))"), "got:\n{out}");
    }

    /// a `Literal` is a set of values, not a class: `isinstance(v, Literal[…])`
    /// raises, and testing the values' class would accept every other value of
    /// it. the check is membership
    #[test]
    fn literal_target_checks_membership() {
        let out = check(
            "from typing import Literal\n\ndef f(a: object):\n    b = a cast! Literal[\"x\", \"y\"]\n",
        );
        // each arm pins the class as well as the value: python's `1 == True`
        // would otherwise let a `bool` satisfy `Literal[1]`
        assert!(
            out.contains(
                "b = _checked_cast_pred(a, lambda _by_cast_value: \
                 ((type(_by_cast_value) is str and _by_cast_value == \"x\") or \
                 (type(_by_cast_value) is str and _by_cast_value == \"y\")))"
            ),
            "got:\n{out}"
        );
        assert!(!out.contains("isinstance"), "got:\n{out}");
    }

    /// a range holds exact ints, so a `bool` or an `int` subclass between its ends is refused
    #[test]
    fn range_target_checks_class_and_ends() {
        let out = check(
            "from ty_extensions import LiteralRange\n\ndef f(a: object):\n    b = a cast! LiteralRange[0, 10]\n    c = a cast? LiteralRange[None, -1] | LiteralRange[5, None]\n",
        );
        assert!(
            out.contains(
                "b = _checked_cast_pred(a, lambda _by_cast_value: \
                 (type(_by_cast_value) is int and 0 <= _by_cast_value <= 9))"
            ),
            "got:\n{out}"
        );
        assert!(
            out.contains(
                "c = _try_cast_pred(a, lambda _by_cast_value: \
                 ((type(_by_cast_value) is int and _by_cast_value <= -2) or \
                 (type(_by_cast_value) is int and 5 <= _by_cast_value)))"
            ),
            "got:\n{out}"
        );
    }

    #[test]
    fn literal_target_through_an_alias_checks_membership() {
        let out = check(
            "from typing import Literal\n\ntype Target = Literal[\"x\", \"y\"]\n\ndef f(a: object):\n    b = a cast? Target\n",
        );
        assert!(
            out.contains(
                "b = _try_cast_pred(a, lambda _by_cast_value: \
                 ((type(_by_cast_value) is str and _by_cast_value == \"x\") or \
                 (type(_by_cast_value) is str and _by_cast_value == \"y\")))"
            ),
            "got:\n{out}"
        );
    }

    /// a one-value `Literal` still needs the trailing comma, or the parens are
    /// grouping rather than a tuple and `in` tests the value itself
    #[test]
    fn single_literal_target_spells_a_tuple() {
        let out =
            check("from typing import Literal\n\ndef f(a: object):\n    b = a cast? Literal[7]\n");
        assert!(
            out.contains(
                "lambda _by_cast_value: (type(_by_cast_value) is int and _by_cast_value == 7)"
            ),
            "got:\n{out}"
        );
    }

    #[test]
    fn literal_none_and_bool_targets_spell_their_values() {
        let out = check(
            "from typing import Literal\n\ndef f(a: object):\n    b = a cast? Literal[True] | None\n",
        );
        assert!(
            out.contains(
                "lambda _by_cast_value: ((type(_by_cast_value) is bool and \
                 _by_cast_value == True) or _by_cast_value is None)"
            ),
            "got:\n{out}"
        );
    }

    /// a user generic's instances carry `__orig_class__`, so the cast can
    /// validate the type arguments rather than just the base class
    #[test]
    fn user_generic_target_checks_arguments() {
        let out = check(
            "class A[T]:\n    t: T\n    def __init__(self, t: T): ...\n\ndef f(x: object):\n    b = x cast! A[int]\n",
        );
        assert!(
            out.contains("b = _checked_cast_pred(x, lambda _by_cast_value: _parametric_is_lenient(_by_cast_value, A[int], (0,)))"),
            "got:\n{out}"
        );
        assert!(out.contains("def _checked_cast_pred"), "got:\n{out}");
        // the deep helper calls `_parametric_is`, so its runtime comes along
        assert!(out.contains("def _parametric_is"), "got:\n{out}");
    }

    #[test]
    fn user_generic_try_target_checks_arguments() {
        let out = check(
            "class A[T]:\n    t: T\n    def __init__(self, t: T): ...\n\ndef f(x: object):\n    b = x cast? A[int]\n",
        );
        assert!(
            out.contains("b = _try_cast_pred(x, lambda _by_cast_value: _parametric_is_lenient(_by_cast_value, A[int], (0,)))"),
            "got:\n{out}"
        );
        assert!(out.contains("def _try_cast_pred"), "got:\n{out}");
    }

    /// the variance codes come from the target's own type parameters, so an
    /// `out T` matches covariantly at runtime
    #[test]
    fn user_generic_target_carries_variance() {
        let out = check(
            "class A[out T]:\n    t: T\n    def __init__(self, t: T): ...\n\ndef f(x: object):\n    b = x cast! A[int]\n",
        );
        assert!(
            out.contains("b = _checked_cast_pred(x, lambda _by_cast_value: _parametric_is_lenient(_by_cast_value, A[int], (1,)))"),
            "got:\n{out}"
        );
    }

    /// the static `cast` never reaches a runtime probe, so a user generic
    /// target stays a plain `typing.cast`
    #[test]
    fn user_generic_static_cast_is_typing_cast() {
        let out = check(
            "class A[T]:\n    t: T\n    def __init__(self, t: T): ...\n\ndef f(x: A[int]):\n    b = x cast A[int]\n",
        );
        assert!(out.contains("b = cast(A[int], x)"), "got:\n{out}");
        assert!(!out.contains("_parametric_is"), "got:\n{out}");
    }

    #[test]
    fn parameterized_builtin_probes_leniently() {
        // regression: `isinstance(v, list[object])` is a runtime error, so the
        // subscripted target must never reach `isinstance`. the probe unwraps it
        // to the origin itself, and checks the arguments only when the value
        // records them
        let out = check("def f(a: object):\n    b = a cast! list[object]\n");
        assert!(
            out.contains("b = _checked_cast_pred(a, lambda _by_cast_value: _parametric_is_lenient(_by_cast_value, list[object], (0,)))"),
            "got:\n{out}"
        );
    }

    /// a union target is the disjunction of its arms, each lowered by its own
    /// kind — the same decomposition an `is`-test uses. it must never become a
    /// single `isinstance` against a tuple containing a parameterized arm
    #[test]
    fn union_arms_are_decomposed() {
        let out = check("def f(a: object):\n    b = a cast? list[int] | None\n");
        assert!(
            out.contains("b = _try_cast_pred(a, lambda _by_cast_value: (_parametric_is_lenient(_by_cast_value, list[int], (0,)) or _by_cast_value is None))"),
            "got:\n{out}"
        );
    }

    #[test]
    fn static_cast_keeps_written_type() {
        // `typing.cast` never reaches `isinstance`, so the exact type is kept
        let out = check("def f(a: list[object]):\n    b = a cast list[object]\n");
        assert!(out.contains("b = cast(list[object], a)"), "got:\n{out}");
    }

    #[test]
    fn value_evaluated_once() {
        let out = check("def f():\n    b = g() cast! int\n");
        assert_eq!(out.matches("g()").count(), 1, "single evaluation:\n{out}");
    }

    #[test]
    fn both_forms_in_one_file() {
        let out = check("def f(a: object, b: object):\n    x = a cast! int\n    y = b cast? str\n");
        assert!(out.contains("x = _checked_cast(a, int)"), "got:\n{out}");
        assert!(out.contains("y = _try_cast(b, str)"), "got:\n{out}");
    }

    #[test]
    fn collection_literal_value_composes() {
        // a bare collection-literal value passes through the wrap intact
        let out = check("x = [1] cast! list[object]\n");
        assert!(out.contains("_checked_cast_pred([1], "), "got:\n{out}");
        assert_eq!(
            out.matches('(').count(),
            out.matches(')').count(),
            "balanced parens:\n{out}"
        );
    }

    /// a statically-proven upcast needs no runtime check: casting a value
    /// already known to be the target degrades to a plain `typing.cast`, which
    /// avoids a probe that (for a subscripted builtin) drops the argument claim
    /// and (for a subscripted protocol) would be a runtime error
    #[test]
    fn redundant_upcast_is_typing_cast() {
        let out = check("class B[T](list[T]): ...\n\ndef f():\n    b = B[int]() cast! list[int]\n");
        assert!(out.contains("b = cast(list[int], B[int]())"), "got:\n{out}");
        assert!(!out.contains("_checked_cast"), "no runtime probe:\n{out}");
    }

    /// the same upcast through `cast?` also degrades — the value always matches,
    /// so no probe or `None` arm is needed at runtime
    #[test]
    fn redundant_try_upcast_is_typing_cast() {
        let out = check("class B[T](list[T]): ...\n\ndef f():\n    b = B[int]() cast? list[int]\n");
        assert!(out.contains("b = cast(list[int], B[int]())"), "got:\n{out}");
        assert!(!out.contains("_try_cast"), "no runtime probe:\n{out}");
    }

    /// subclassing a subscripted protocol is a redundant upcast too — a bare
    /// `isinstance(v, Sequence[object])` would raise, so it must not be emitted
    #[test]
    fn redundant_upcast_to_protocol_is_typing_cast() {
        let out = check(
            "from collections.abc import Sequence\n\nclass A[T](Sequence[T]):\n    def __getitem__(self, i): ...  # type: ignore\n    def __len__(self): ...\n\ndef f():\n    a = A[int]() cast! Sequence[object]\n",
        );
        assert!(
            out.contains("a = cast(Sequence[object], A[int]())"),
            "got:\n{out}"
        );
        assert!(
            !out.contains("_checked_cast") && !out.contains("_parametric_is"),
            "no runtime probe:\n{out}"
        );
    }

    /// a genuine cast whose value is *not* already the target keeps its probe
    #[test]
    fn non_redundant_cast_keeps_probe() {
        // (the probe is lenient: an unreified value passes the argument check)
        let out = check("def f(a: object):\n    b = a cast! list[int]\n");
        assert!(
            out.contains("b = _checked_cast_pred(a, lambda _by_cast_value: _parametric_is_lenient(_by_cast_value, list[int], (0,)))"),
            "got:\n{out}"
        );
    }

    /// a data-member protocol target has no `__orig_class__` to probe, but its
    /// members are checked structurally against the value's reified annotations
    #[test]
    fn data_member_protocol_cast_checks_structurally() {
        let out = check(
            "from typing import Protocol\n\nclass A[T](Protocol):\n    a: T\n\ndef f(x: object):\n    b = x cast! A[int]\n",
        );
        assert!(
            out.contains("b = _checked_cast_pred(x, lambda _by_cast_value: _by_protocol_is(_by_cast_value, [(\"attr\", \"a\", int, 0)]))"),
            "got:\n{out}"
        );
        assert!(out.contains("def _checked_cast_pred"), "got:\n{out}");
        // the structural helper calls `_by_protocol_is`, so its runtime comes along
        assert!(out.contains("def _by_protocol_is"), "got:\n{out}");
    }

    #[test]
    fn data_member_protocol_try_cast_checks_structurally() {
        let out = check(
            "from typing import Protocol\n\nclass A[T](Protocol):\n    a: T\n\ndef f(x: object):\n    b = x cast? A[bool]\n",
        );
        assert!(
            out.contains("b = _try_cast_pred(x, lambda _by_cast_value: _by_protocol_is(_by_cast_value, [(\"attr\", \"a\", bool, 0)]))"),
            "got:\n{out}"
        );
        assert!(out.contains("def _try_cast_pred"), "got:\n{out}");
    }

    /// a method member is checkable too — its return type is validated against
    /// the value method's reified return annotation
    #[test]
    fn method_protocol_cast_checks_structurally() {
        let out = check(
            "from typing import Protocol\n\nclass M[T](Protocol):\n    def get(self) -> T: ...\n\ndef f(x: object):\n    b = x cast! M[int]\n",
        );
        assert!(
            out.contains("b = _checked_cast_pred(x, lambda _by_cast_value: _by_protocol_is(_by_cast_value, [(\"method\", \"get\", [], (int, 1))]))"),
            "got:\n{out}"
        );
        assert!(out.contains("def _by_method_matches"), "got:\n{out}");
    }

    /// a protocol whose member has no runtime spelling (a callable attribute)
    /// still has no runtime residue, so the checked cast degrades to
    /// `typing.cast` rather than an `isinstance` against the protocol
    #[test]
    fn unspellable_protocol_cast_degrades_to_typing_cast() {
        let out = check(
            "from typing import Protocol\nfrom collections.abc import Callable\n\nclass M[T](Protocol):\n    cb: Callable[[T], T]\n\ndef f(x: object):\n    b = x cast! M[int]\n",
        );
        assert!(out.contains("b = cast(M[int], x)"), "got:\n{out}");
        assert!(
            !out.contains("_checked_cast") && !out.contains("_by_protocol_is"),
            "no runtime probe against an unspellable protocol:\n{out}"
        );
    }

    /// the same degradation applies to `cast?`
    #[test]
    fn unspellable_protocol_try_cast_degrades_to_typing_cast() {
        let out = check(
            "from typing import Protocol\nfrom collections.abc import Callable\n\nclass M[T](Protocol):\n    cb: Callable[[T], T]\n\ndef f(x: object):\n    b = x cast? M[int]\n",
        );
        assert!(out.contains("b = cast(M[int], x)"), "got:\n{out}");
        assert!(!out.contains("_try_cast"), "no probe:\n{out}");
    }

    /// a static `cast` to a data-member protocol emits no structural probe —
    /// the value already conforms, so there is nothing to test
    #[test]
    fn data_member_protocol_static_cast_is_typing_cast() {
        let out = check(
            "from typing import Protocol\n\nclass A[T](Protocol):\n    a: T\n\ndef f(x: A[int]):\n    b = x cast A[int]\n",
        );
        assert!(out.contains("b = cast(A[int], x)"), "got:\n{out}");
        assert!(!out.contains("_by_protocol_is"), "got:\n{out}");
    }

    /// a value typed by a *reified* type parameter carries the answer in a
    /// runtime cell, so the cast is checked exactly — no argument is assumed.
    /// this is the same `TokenEq` lowering `x is list[int]` uses
    #[test]
    fn reified_type_parameter_compares_its_cell() {
        let out = transpile(
            "def f[T](data: list[T]):\n    x = data cast? list[int]\n    return x\n",
            &Config {
                min_version: PythonVersion::PY313,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            out.contains("x = _try_cast_pred(data, lambda _by_cast_value: (T == int))"),
            "reified cell compared: {out}"
        );
        assert!(
            out.contains("@generic  # basedpython: reified"),
            "the parametric cast must reify T: {out}"
        );
    }

    /// a union mixing a user generic with a plain class lowers each arm by its
    /// own kind, exactly as the `is`-test does
    #[test]
    fn union_mixes_probe_and_isinstance_per_arm() {
        let out = check(
            "class A[T]:\n    t: T\n    def __init__(self, t: T): ...\n\ndef f(a: object):\n    b = a cast! A[int] | str\n",
        );
        assert!(
            out.contains(
                "b = _checked_cast_pred(a, lambda _by_cast_value: \
                 (_parametric_is_lenient(_by_cast_value, A[int], (0,)) \
                 or isinstance(_by_cast_value, str)))"
            ),
            "each arm lowered by its own kind: {out}"
        );
    }

    #[test]
    fn cast_identifier_unaffected() {
        // plain `cast(...)` and `cast = ...` stay untouched
        let out = check("cast = 5\nb = cast\n");
        assert!(!out.contains("_checked_cast"), "got:\n{out}");
    }

    /// the parentheses around a target are the cast's, which replaces them with the target
    #[test]
    fn a_parenthesized_target_is_replaced_whole() {
        let out = check(
            "def f(o: object):\n    a = o cast! (int | str)\n    b = o cast? (int\n        | str)\n    \
             return (o cast (object)) is None\n",
        );
        for line in [
            "    a = _checked_cast(o, (int, str))\n",
            "    b = _try_cast(o, (int, str))\n",
            "cast(object, o)",
        ] {
            assert!(out.contains(line), "`{line}` is missing from:\n{out}");
        }
    }
}
