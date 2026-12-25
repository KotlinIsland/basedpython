//! Lowering for the `cast`, `cast!` and `cast?` infix operators.
//!
//! All three parse as an `ExprCall` whose `func` is a synthetic `Name("cast")`
//! and whose `arguments` are `[type, value]`; the [`CastKind`] distinguishes
//! them:
//!
//! - **[`CastKind::Static`]** — `<value> cast <type>`, a purely static
//!   reinterpretation with no runtime residue, lowered to the value alone. ty
//!   only accepts it when the value already is the target, so there is nothing
//!   left to verify.
//! - **[`CastKind::Checked`]** — `<value> cast! <type>`. Verifies the value at
//!   runtime and raises a `TypeError` on a mismatch, so `"1" cast! int` errors.
//!   Its type is `type`.
//! - **[`CastKind::Try`]** — `<value> cast? <type>`, the *safe* cast: it yields
//!   the value when the check holds and `None` otherwise, so its type is
//!   `type | None`.
//!
//! Each is rewritten to a helper call, or to the value alone when there is
//! nothing to check. The value is a [`Fragment::Operand`] passthrough, so lowerings inside it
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
//! degrades to the value alone and is reported by ty's `erased-cast-argument`.

use std::collections::BTreeSet;

use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{CastKind, Expr, ExprCall, Stmt};
use ruff_python_trivia::{SimpleTokenKind, SimpleTokenizer};
use ruff_text_size::{Ranged, TextRange};

use super::ast_driver::{Fragment, PassContext, TypeAwarePass};
use super::operand::Operand;
use super::parametric_is::{Place, PredicateRuntime, ProbeStrictness, build_predicate};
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

    /// the call this form opens
    fn open_call(self) -> &'static str {
        match self {
            Self::Checked => "_checked_cast(",
            Self::Try => "_try_cast(",
            Self::CheckedPredicate => "_checked_cast_pred(",
            Self::TryPredicate => "_try_cast_pred(",
        }
    }

    /// the runtime helper this form calls
    fn runtime(self) -> crate::runtime::Helper {
        match self {
            Self::Checked => crate::runtime::CHECKED_CAST,
            Self::Try => crate::runtime::TRY_CAST,
            Self::CheckedPredicate => crate::runtime::CHECKED_CAST_PRED,
            Self::TryPredicate => crate::runtime::TRY_CAST_PRED,
        }
    }
}

struct CastLower<'a> {
    source: &'a str,
    types: &'a dyn TypeInfo,
    written: WrittenNames<'a>,
    edits: Vec<(TextRange, Vec<Fragment>)>,
    /// the ` cast T` after the value of each cast that checks nothing, and what stands in its
    /// place: nothing, or the space that keeps the tokens on either side apart
    deletions: Vec<(TextRange, String)>,
    used: BTreeSet<Helper>,
    /// the runtime helpers the emitted predicates call
    runtimes: BTreeSet<PredicateRuntime>,
}

impl<'a> CastLower<'a> {
    fn new(source: &'a str, types: &'a dyn TypeInfo, written: WrittenNames<'a>) -> Self {
        Self {
            source,
            types,
            written,
            edits: Vec::new(),
            deletions: Vec::new(),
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
            Some(CastCheck::Members(members)) => (
                helper.as_predicate(),
                vec![
                    Fragment::Function("lambda".to_owned(), FunctionRecord::Helper),
                    Fragment::Lit(format!(" {CAST_VALUE_PARAM}: {CAST_VALUE_PARAM} in ")),
                    Fragment::Code(format!(
                        "({}{})",
                        members.join(", "),
                        if members.len() == 1 { "," } else { "" },
                    )),
                ],
            ),
            _ => (helper, vec![Fragment::Operand(Operand::element(type_arg))]),
        }
    }

    /// `whole`, a cast of `value_arg` to `type_arg`, as a call of `helper` that checks the
    /// value against the type
    fn emit(&mut self, whole: TextRange, type_arg: &Expr, value_arg: &Expr, helper: Helper) {
        let (helper, rest) = self.target(value_arg, type_arg, helper);
        self.used.insert(helper);
        let mut fragments = vec![
            Fragment::Lit(helper.open_call().to_owned()),
            Fragment::Operand(Operand::element(value_arg)),
            Fragment::Lit(", ".to_owned()),
        ];
        fragments.extend(rest);
        fragments.push(Fragment::Lit(")".to_owned()));
        self.edits.push((whole, fragments));
    }

    /// `call`, a cast with nothing to check at runtime, as its value alone: what follows the
    /// value, from the parentheses it was written in to the end of the type, is deleted, so the
    /// type isn't evaluated either, and what lowers inside it is gone with it. the value keeps
    /// its parentheses, which `y = (x := f()) cast int` and `g((yield) cast int)` need, and a
    /// comment or a backslash between the value and `cast` goes with the cast
    fn emit_value(&mut self, call: &ExprCall) {
        let [_, value] = &*call.arguments.args else {
            return;
        };
        let mut start = value.end();
        for token in SimpleTokenizer::starts_at(value.end(), self.source) {
            match token.kind() {
                SimpleTokenKind::RParen => start = token.end(),
                kind if kind.is_trivia() => {}
                _ => break,
            }
        }
        // `[0x1 cast (int)for x in l]` is `[0x1 for x in l]`: the value's last token and the
        // one after the type would otherwise run together, as `0x1for`
        let joins = |before: Option<char>, after: Option<char>| {
            let word = |c: char| c.is_alphanumeric() || c == '_';
            before.is_some_and(word) && after.is_some_and(|c| word(c) || c == '"' || c == '\'')
        };
        let before = self.source[..start.to_usize()].chars().next_back();
        let after = self.source[call.end().to_usize()..].chars().next();
        let replacement = if joins(before, after) { " " } else { "" };
        self.deletions
            .push((TextRange::new(start, call.end()), replacement.to_owned()));
    }
}

/// whether `call`, a cast, checks its value at runtime, and so writes its type in the output.
/// one that doesn't is its value alone, and the type it was written with isn't evaluated, so the
/// lowerings of what is in the type (the class an anonymous named tuple is declared as, an inline
/// protocol's) have nothing to write
///
/// a static `cast` never checks. a `cast!` or `cast?` of a value the checker proves is the target
/// has nothing to check, as the check would always pass, and for a subscripted protocol or builtin
/// target it can't even run. a method-bearing protocol target has no faithful check at all, so it
/// degrades the same way rather than emit an `isinstance` against the protocol, which raises
pub(crate) fn checks_its_value(types: &dyn TypeInfo, call: &ExprCall) -> bool {
    let Some(cast_kind) = call.cast_kind else {
        return false;
    };
    let [type_arg, value_arg] = &*call.arguments.args else {
        return false;
    };
    cast_kind != CastKind::Static
        && !types.cast_is_redundant(value_arg, type_arg)
        && !types.cast_target_is_unverifiable(type_arg)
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
            match cast_kind {
                CastKind::Static => self.emit_value(call),
                _ if !checks_its_value(self.types, call) => self.emit_value(call),
                CastKind::Checked => self.emit(expr.range(), type_arg, value_arg, Helper::Checked),
                CastKind::Try => self.emit(expr.range(), type_arg, value_arg, Helper::Try),
            }
        }
        walk_expr(self, expr);
    }
}

pub(crate) struct CheckedCastPass<'src> {
    pub(crate) source: &'src str,
    pub(crate) written: WrittenNames<'src>,
}

impl TypeAwarePass for CheckedCastPass<'_> {
    /// a checked cast builds its runtime check from the checker's reading of the type it
    /// checks against, and leaves the type out where the checker settles the check without
    /// it (an operand whose type cannot hold the target), so it writes these lowerings of the
    /// type as written itself. the emitted name of a `private` class is included. a cast that
    /// checks nothing deletes its type, which accounts for what lowers inside it
    fn subsumes(&self) -> &'static [super::ast_driver::Lowering] {
        &[
            super::ast_driver::Lowering::AnonNamedTuple,
            super::ast_driver::Lowering::Callable,
            super::ast_driver::Lowering::ClassSubscript,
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
            super::ast_driver::Lowering::TopStar,
            super::ast_driver::Lowering::TupleLiteralType,
            super::ast_driver::Lowering::TypedDictLiteral,
            super::ast_driver::Lowering::Typeof,
            super::ast_driver::Lowering::VisibilityRename,
        ]
    }

    fn run(&self, stmts: &[Stmt], types: &dyn TypeInfo, ctx: &mut PassContext) {
        let mut inner = CastLower::new(self.source, types, self.written);
        for stmt in stmts {
            inner.visit_stmt(stmt);
        }
        ctx.text_edits.extend(std::mem::take(&mut inner.deletions));
        if inner.edits.is_empty() {
            return;
        }
        // `_parametric_is` / `_by_protocol_is` must precede the predicates that
        // call them
        for runtime in inner.runtimes {
            ctx.runtime.extend(runtime.helpers());
        }
        for helper in &inner.used {
            ctx.runtime.insert(helper.runtime());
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

    /// a literal target is compared by its value. written as a type it is `Literal[1]`, which
    /// nothing equals
    #[test]
    fn a_literal_target_is_compared_by_value() {
        for (target, class, value) in [
            ("1", "int", "1"),
            ("-1", "int", "-1"),
            ("True", "bool", "True"),
            ("\"a\"", "str", "\"a\""),
            ("b\"a\"", "bytes", "b\"a\""),
        ] {
            let out = check(&format!("def f(a: object):\n    b = a cast! {target}\n"));
            let test = format!("(type(_by_cast_value) is {class} and _by_cast_value == {value})");
            assert!(out.contains(&test), "`{test}` is missing from:\n{out}");
        }
    }

    /// the plain `cast` is a static reinterpretation — ty only accepts it where
    /// the value already is the target, so it has no runtime residue at all: no
    /// call, no import, and no evaluation of the type
    #[test]
    fn static_cast_is_its_value() {
        let out = check("def f(a: int):\n    b = a cast object\n");
        assert!(out.contains("    b = a\n"), "got:\n{out}");
        assert!(!out.contains("cast"), "got:\n{out}");
    }

    /// a type naming a class imported only for the checker is never evaluated, as the type
    /// isn't written
    #[test]
    fn a_static_cast_to_a_class_imported_for_the_checker_writes_nothing_of_it() {
        let out = check(
            "from typing import TYPE_CHECKING\nif TYPE_CHECKING:\n    from decimal import Decimal\n\n\
             def f(d: Decimal):\n    return d cast Decimal | None\n",
        );
        assert!(out.contains("    return d\n"), "got:\n{out}");
    }

    /// a cast that checks nothing loses the ` cast T` after its value, and the value keeps the
    /// parentheses it was written in: `y = x := 1` and `g(yield)` aren't python
    #[test]
    fn a_value_keeps_the_parentheses_it_was_written_in() {
        let out = check(
            "def f(n: int):\n    a = (x := n) cast int\n    b = -n cast int\n    \
             c = (n cast int).bit_length()\n    d = [n] cast list[int]\n    return a, b, c, d, x\n",
        );
        for line in [
            "    a = (x := n)\n",
            "    b = -n\n",
            "    c = (n).bit_length()\n",
            "    d = [n]\n",
        ] {
            assert!(out.contains(line), "`{line}` is missing from:\n{out}");
        }
    }

    /// a comment or a backslash between the value and `cast` goes with the cast, which would
    /// otherwise leave the rest of the line in the comment, or continue onto the next statement
    #[test]
    fn a_comment_or_a_backslash_before_the_cast_goes_with_it() {
        let out = check(
            "def f(a: int) -> object:\n    b = (a  # note\n    cast object)\n    \
             c = a \\\n        cast object\n    return b, c\n",
        );
        assert!(out.contains("    b = (a)\n"), "got:\n{out}");
        assert!(out.contains("    c = a\n    return b, c\n"), "got:\n{out}");
    }

    /// the value's last token and the one after the type are kept apart: `0x1for` is a
    /// different number, and `xif` a different name
    #[test]
    fn the_tokens_either_side_of_a_cast_are_kept_apart() {
        let out = check(
            "def f(x: int, c: bool, l: list[int]) -> object:\n    a = [0x1 cast (int)for y in l]\n    \
             b = x cast (int)if c else 0\n    return a, b\n",
        );
        assert!(out.contains("    a = [0x1 for y in "), "got:\n{out}");
        assert!(out.contains("    b = x if c else 0\n"), "got:\n{out}");
    }

    /// the type of a cast that checks nothing isn't written, so no class is declared for an
    /// anonymous named tuple, an inline protocol or a typed dict in it, and no runtime for one
    #[test]
    fn a_static_cast_declares_nothing_for_its_type() {
        let out = check(
            "def f(x: object):\n    a = x cast (p: int) | object\n    \
             b = x cast protocol(n: int) | object\n    c = x cast {\"k\": int} | object\n    \
             return a, b, c\n",
        );
        for absent in [
            "_AnonNamedTuple_",
            "_Protocol_",
            "_TypedDict_",
            "NamedTuple",
            "_ByProtocol",
        ] {
            assert!(!out.contains(absent), "`{absent}` is in:\n{out}");
        }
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
            "from _basedpython_extensions import LiteralRange\n\ndef f(a: object):\n    b = a cast! LiteralRange[0, 10]\n    c = a cast? LiteralRange[None, -1] | LiteralRange[5, None]\n",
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
    /// target is the value alone
    #[test]
    fn user_generic_static_cast_is_its_value() {
        let out = check(
            "class A[T]:\n    t: T\n    def __init__(self, t: T): ...\n\ndef f(x: A[int]):\n    b = x cast A[int]\n",
        );
        assert!(out.contains("    b = x\n"), "got:\n{out}");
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
    /// already known to be the target degrades to the value alone, which
    /// avoids a probe that (for a subscripted builtin) drops the argument claim
    /// and (for a subscripted protocol) would be a runtime error
    #[test]
    fn redundant_upcast_is_its_value() {
        let out = check("class B[T](list[T]): ...\n\ndef f():\n    b = B[int]() cast! list[int]\n");
        assert!(out.contains("    b = B[int]()\n"), "got:\n{out}");
        assert!(!out.contains("_checked_cast"), "no runtime probe:\n{out}");
    }

    /// the same upcast through `cast?` also degrades — the value always matches,
    /// so no probe or `None` arm is needed at runtime
    #[test]
    fn redundant_try_upcast_is_its_value() {
        let out = check("class B[T](list[T]): ...\n\ndef f():\n    b = B[int]() cast? list[int]\n");
        assert!(out.contains("    b = B[int]()\n"), "got:\n{out}");
        assert!(!out.contains("_try_cast"), "no runtime probe:\n{out}");
    }

    /// subclassing a subscripted protocol is a redundant upcast too — a bare
    /// `isinstance(v, Sequence[object])` would raise, so it must not be emitted
    #[test]
    fn redundant_upcast_to_protocol_is_its_value() {
        let out = check(
            "from collections.abc import Sequence\n\nclass A[T](Sequence[T]):\n    def __getitem__(self, i): ...  # type: ignore\n    def __len__(self): ...\n\ndef f():\n    a = A[int]() cast! Sequence[object]\n",
        );
        assert!(out.contains("    a = A[int]()\n"), "got:\n{out}");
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
    /// still has no runtime residue, so the checked cast degrades to its value
    /// alone rather than an `isinstance` against the protocol
    #[test]
    fn unspellable_protocol_cast_degrades_to_its_value() {
        let out = check(
            "from typing import Protocol\nfrom collections.abc import Callable\n\nclass M[T](Protocol):\n    cb: Callable[[T], T]\n\ndef f(x: object):\n    b = x cast! M[int]\n",
        );
        assert!(out.contains("    b = x\n"), "got:\n{out}");
        assert!(
            !out.contains("_checked_cast") && !out.contains("_by_protocol_is"),
            "no runtime probe against an unspellable protocol:\n{out}"
        );
    }

    /// the same degradation applies to `cast?`
    #[test]
    fn unspellable_protocol_try_cast_degrades_to_its_value() {
        let out = check(
            "from typing import Protocol\nfrom collections.abc import Callable\n\nclass M[T](Protocol):\n    cb: Callable[[T], T]\n\ndef f(x: object):\n    b = x cast? M[int]\n",
        );
        assert!(out.contains("    b = x\n"), "got:\n{out}");
        assert!(!out.contains("_try_cast"), "no probe:\n{out}");
    }

    /// a static `cast` to a data-member protocol emits no structural probe —
    /// the value already conforms, so there is nothing to test
    #[test]
    fn data_member_protocol_static_cast_is_its_value() {
        let out = check(
            "from typing import Protocol\n\nclass A[T](Protocol):\n    a: T\n\ndef f(x: A[int]):\n    b = x cast A[int]\n",
        );
        assert!(out.contains("    b = x\n"), "got:\n{out}");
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
            out.contains("x = _try_cast_pred(data, lambda _by_cast_value: (isinstance(_by_cast_value, list) and T == int))"),
            "reified cell compared: {out}"
        );
        assert!(
            out.contains("@generic  # basedpython: reified"),
            "the parametric cast must reify T: {out}"
        );
    }

    /// a static cast reads nothing of its type when it runs, so a type parameter in it doesn't
    /// make the function reified, which needs python 3.12
    #[test]
    fn a_static_cast_to_a_type_parameter_reifies_nothing() {
        let out = transpile(
            "def f[T](data: list[T]):\n    x = data cast list[T]\n    return x\n",
            &Config {
                min_version: PythonVersion::PY39,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(out.contains("    x = data\n"), "got: {out}");
        assert!(!out.contains("reified"), "got: {out}");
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
            "return (o is None)",
        ] {
            assert!(out.contains(line), "`{line}` is missing from:\n{out}");
        }
    }
}
