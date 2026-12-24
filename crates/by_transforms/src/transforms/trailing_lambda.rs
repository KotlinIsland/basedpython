//! Lowering for trailing lambda blocks.
//!
//! The parser turns
//!
//! ```text
//! f(2):
//!     print(it)
//! ```
//!
//! into a synthetic `StmtFunctionDef` (`is_trailing_lambda`) whose single
//! decorator carries the called expression and whose body is the suite. The
//! lowering re-emits it as a named function followed by the call with the
//! function appended as its last argument:
//!
//! ```text
//! def _trailing_lambda_0(it=None):
//!     print(it)
//! f(2, a=_trailing_lambda_0)
//! ```
//!
//! The argument is passed by keyword — the callee's last declared parameter,
//! read from ty ([`TypeInfo::trailing_lambda_keyword`]) — so `f:` binds the
//! lambda to the last parameter even when earlier parameters are defaulted.
//! When the callee's signature is not inspectable the lambda is appended
//! positionally instead.
//!
//! A block can also stand as a statement's value, where the parser wraps it in
//! an `ExprStatement`. The rewrite is the same, keyed on the enclosing
//! statement instead of the block's own range so the `def` is hoisted in front
//! of the whole line:
//!
//! ```text
//! def _trailing_lambda_0(it=None):
//!     print(it)
//! a = f(2, a=_trailing_lambda_0)
//! ```
//!
//! The whole statement is one template edit: the suite and the called
//! expression pass through as [`Fragment::Src`] spans, so comments survive
//! and lowerings nested inside them (a `??` argument, a `cast` callee, a
//! nested trailing lambda in the body) still compose.

use ruff_python_ast::helpers::{trailing_block_assignments, trailing_block_definitely_assigns};
use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{ArgOrKeyword, Expr, ExprCall, Stmt, StmtFunctionDef, StmtReturn};
use ruff_python_trivia::{SimpleTokenKind, SimpleTokenizer};
use ruff_text_size::{Ranged, TextRange, TextSize};

use super::ast_driver::{Fragment, PassContext, TypeAwarePass};
use super::extension::lone_generator_edit;
use super::source_util::line_indent;
use crate::WrittenNames;
use crate::functions::FunctionRecord;
use crate::type_info::{CaptureKind, TypeInfo};
use ty_python_semantic::ImplicitReceiverReference;

/// The parameter a block binds its callback's implicit receiver to. The body
/// spells it `self`, which [`implicit_receiver`] rewrites to this name — a name
/// the source cannot produce, so a method's own `self` is never shadowed
///
/// [`implicit_receiver`]: super::implicit_receiver
pub(crate) const RECEIVER_PARAMETER: &str = "_by_self";

/// the call the block of `function` is an argument of, `None` where the callee is written without
/// parentheses. a `cast` and a string tag are calls with none in the source either, whose
/// arguments can't be extended in place, which `trailing_lambda_callee` tells apart too
fn block_call(function: &StmtFunctionDef) -> Option<&ExprCall> {
    let signature_callee = function.trailing_lambda_callee()?;
    let [decorator] = function.decorator_list.as_slice() else {
        return None;
    };
    let callee = match &decorator.expression {
        Expr::Await(await_expr) => await_expr.value.as_ref(),
        expression => expression,
    };
    callee
        .as_call_expr()
        .filter(|call| std::ptr::eq(signature_callee, call.func.as_ref()))
}

struct TrailingLambdaLower<'a, 'src> {
    source: &'src str,
    written: WrittenNames<'src>,
    sites: &'src super::call_site::CallSites<'src>,
    types: &'a dyn TypeInfo,
    errors: Vec<String>,
    edits: Vec<(TextRange, Vec<Fragment>)>,
    /// monotonic across the file so sibling lambdas get distinct names
    counter: usize,
    /// the statement currently being walked, which a block written as its value
    /// is rewritten against rather than against its own range
    enclosing: TextRange,
    /// set on entering the [`ExprStatement`] that wraps a block, and taken by
    /// that block — the only statement reachable in between
    ///
    /// [`ExprStatement`]: ruff_python_ast::ExprStatement
    wrapper: Option<TextRange>,
}

/// Collects the `return` statements a `once` block propagates to the enclosing
/// function — those directly in the block, in source order. Nested functions
/// and classes are their own `return` target and are not descended into.
struct BlockReturns<'ast> {
    returns: Vec<&'ast StmtReturn>,
}

impl<'ast> Visitor<'ast> for BlockReturns<'ast> {
    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        match stmt {
            Stmt::FunctionDef(_) | Stmt::ClassDef(_) => return,
            Stmt::Return(ret) => self.returns.push(ret),
            _ => {}
        }
        walk_stmt(self, stmt);
    }
}

impl TrailingLambdaLower<'_, '_> {
    /// a function name that is unbound at the statement's scope and unused by
    /// earlier lowerings in this run. The derived `{name}_return` cell (used to
    /// carry a `once` block's return value) must be free too, so both are checked
    fn fresh_name(&mut self, anchor: &Expr) -> String {
        loop {
            let name = format!("_trailing_lambda_{}", self.counter);
            self.counter += 1;
            if self.types.is_unbound_at(&name, anchor)
                && self.types.is_unbound_at(&format!("{name}_return"), anchor)
            {
                return name;
            }
        }
    }

    /// The `global` / `nonlocal` lines a block needs so its assignments write
    /// through to the enclosing scope instead of shadowing it with a fresh
    /// local, plus the names to pre-initialize in the enclosing scope (a fresh
    /// binding a `once` block leaks needs a prior enclosing binding for its
    /// `nonlocal` to be valid). Returns `(lines to splice after `def …(it):`,
    /// names to pre-init before the `def`)`. This is what lets `f:\n    a = 2`
    /// update an enclosing `a` without a manual `nonlocal a`.
    fn capture_declarations(&self, function: &StmtFunctionDef) -> (Option<String>, Vec<String>) {
        // a fresh binding survives only from a `once` block that unconditionally
        // binds it, matching the type checker's write-back
        let is_once = function
            .trailing_lambda_callee()
            .is_some_and(|callee| self.types.trailing_lambda_callee_is_once(callee));

        let mut globals: Vec<&str> = Vec::new();
        let mut nonlocals: Vec<&str> = Vec::new();
        let mut preinits: Vec<String> = Vec::new();
        for name in trailing_block_assignments(&function.body) {
            let id = name.id.as_str();
            // a bare assignment to one of the receiver's members is an attribute
            // write, not a name binding, so there is nothing for the closure to
            // capture and nothing to pre-initialize
            if matches!(
                self.types.implicit_receiver_name(name),
                Some(ImplicitReceiverReference::Member)
            ) {
                continue;
            }
            match self.types.trailing_block_capture(id, name) {
                Some(CaptureKind::Global) => globals.push(id),
                Some(CaptureKind::Nonlocal) => nonlocals.push(id),
                // a name bound in no enclosing scope is a fresh binding; it
                // survives a `once` block that unconditionally binds it
                None if is_once && trailing_block_definitely_assigns(&function.body, id) => {
                    match self.types.trailing_block_fresh_capture(name) {
                        Some(CaptureKind::Global) => globals.push(id),
                        Some(CaptureKind::Nonlocal) => {
                            nonlocals.push(id);
                            preinits.push(id.to_owned());
                        }
                        None => {}
                    }
                }
                None => {}
            }
        }

        let mut lines: Vec<String> = Vec::new();
        if !globals.is_empty() {
            lines.push(format!("global {}", globals.join(", ")));
        }
        if !nonlocals.is_empty() {
            lines.push(format!("nonlocal {}", nonlocals.join(", ")));
        }
        if lines.is_empty() {
            return (None, preinits);
        }
        let indent = line_indent(
            self.source,
            function
                .body
                .first()
                .map_or(function.range().start(), |stmt| stmt.range().start()),
        );
        let mut out = String::new();
        for line in &lines {
            out.push('\n');
            out.push_str(indent);
            out.push_str(line);
        }
        (Some(out), preinits)
    }

    /// the arguments of `call`, a block's callee, with `block` added to them: ahead of the
    /// keyword arguments when it is passed by position, and last when it is `by_keyword`
    fn arguments_with_block(
        &self,
        call: &ExprCall,
        block: &str,
        by_keyword: bool,
    ) -> Vec<Fragment> {
        let arguments = &call.arguments;
        let (start, end) = (arguments.start(), arguments.end());
        let first_keyword = arguments.iter_source_order().find_map(|argument| {
            matches!(argument, ArgOrKeyword::Keyword(_)).then(|| argument.range().start())
        });
        if !by_keyword && let Some(keyword) = first_keyword {
            return vec![
                Fragment::Src(TextRange::new(start, keyword)),
                Fragment::Lit(format!("{block}, ")),
                Fragment::Src(TextRange::new(keyword, end)),
            ];
        }
        // the `context` lowering inserts its keyword arguments at the closing parenthesis, with a
        // separator read from the source alone. a refused one is reported by that lowering, which
        // writes nothing for it
        let fills_context = self
            .types
            .implicit_context_arguments(call)
            .is_ok_and(|implicit| !implicit.is_empty());
        let is_empty = arguments.is_empty();
        let ends_with_comma = super::context_params::ends_with_comma(self.source, arguments);
        let separator = if is_empty {
            ""
        } else if ends_with_comma {
            " "
        } else {
            ", "
        };
        let rparen = end - TextSize::from(1);
        let written = Fragment::Src(TextRange::new(start, rparen));
        match (fills_context, by_keyword) {
            (false, _) => vec![written, Fragment::Lit(format!("{separator}{block})"))],
            (true, true) => vec![written, Fragment::Lit(format!(", {block})"))],
            // the source passed through from the parenthesis on takes in what is inserted there,
            // which reads the separator ahead of it as the one it needs itself
            (true, false) => {
                let after = if is_empty || ends_with_comma {
                    ", "
                } else {
                    ""
                };
                vec![
                    written,
                    Fragment::Lit(format!("{separator}{block}{after}")),
                    Fragment::Src(TextRange::new(rparen, end)),
                ]
            }
        }
    }

    /// Rewrites one block. `stmt_range` is the statement the block occupies —
    /// its own when it stands alone, and the enclosing assignment when it is
    /// that assignment's value, so the `def` is hoisted in front of the whole
    /// line and everything before the callee (`a = `) is carried through.
    fn process(&mut self, function: &StmtFunctionDef, stmt_range: TextRange) {
        let [decorator] = function.decorator_list.as_slice() else {
            return;
        };
        // `await f(x):` hangs the block on the call. the `await` stays where it
        // was written: it falls inside the statement span the rewrite re-emits
        let callee = match &decorator.expression {
            Expr::Await(await_expr) => await_expr.value.as_ref(),
            expression => expression,
        };

        // the header colon sits between the called expression and the suite, with
        // nothing before it but the ends of the parentheses opened ahead of the callee
        let mut closing = 0;
        let mut header_end = callee.range().end();
        let mut colon = None;
        for token in SimpleTokenizer::new(
            self.source,
            TextRange::new(callee.range().end(), stmt_range.end()),
        )
        .skip_trivia()
        {
            match token.kind() {
                SimpleTokenKind::RParen => {
                    closing += 1;
                    header_end = token.end();
                }
                SimpleTokenKind::Colon => {
                    colon = Some(token.start());
                    break;
                }
                _ => break,
            }
        }
        let Some(colon) = colon else {
            return;
        };

        let name = self.fresh_name(callee);
        let indent = line_indent(self.source, stmt_range.start());

        // a call with no parentheses in the source is treated like a plain
        // expression and wrapped instead
        let Some(signature_callee) = function.trailing_lambda_callee() else {
            return;
        };
        let plain_call = block_call(function);
        let keyword = self.types.trailing_lambda_keyword(signature_callee);
        let mut trailing_argument = match &keyword {
            Some(keyword) => format!("{keyword}={name}"),
            None => name.clone(),
        };
        // a callee written without parentheses has no argument list for the `context`
        // lowering to complete, so the call made here writes its `context` arguments too
        if plain_call.is_none() {
            match self
                .types
                .implicit_block_context_arguments(signature_callee)
            {
                Ok(implicit) => {
                    for argument in implicit {
                        trailing_argument.push_str(", ");
                        trailing_argument.push_str(&argument.keyword(self.written, self.sites));
                    }
                }
                Err(error) => self.errors.push(error),
            }
        }

        // basedpython: a `once` block runs exactly once, so its `return` targets
        // the enclosing function. collect the block's returns; when present, a
        // list cell captures the returned value (see `push_body_capturing_returns`)
        // and the enclosing function returns it after the call — an empty cell
        // meaning the block never returned
        let returns = if self.types.trailing_lambda_callee_is_once(signature_callee) {
            let mut collector = BlockReturns {
                returns: Vec::new(),
            };
            for stmt in &function.body {
                collector.visit_stmt(stmt);
            }
            collector.returns
        } else {
            Vec::new()
        };
        let ret_cell = format!("{name}_return");

        // write-through declarations (spliced after `def …:`) and the fresh
        // surviving bindings to pre-init before it
        let (declarations, preinits) = self.capture_declarations(function);

        // a receiver callback is called with its receiver first, so the block
        // declares a parameter for it ahead of `it`. both default to `None` so a
        // callback whose type takes fewer arguments (`() -> None`, invoked as
        // `fn()`) can still call the block, which always declares them
        let parameters = if self.types.trailing_lambda_callback_has_receiver(function) {
            format!("{RECEIVER_PARAMETER}=None, it=None")
        } else {
            "it=None".to_owned()
        };
        let mut fragments = Vec::new();
        if !returns.is_empty() {
            fragments.push(Fragment::Lit(format!("{ret_cell} = []\n{indent}")));
        }
        // a fresh binding a `once` block leaks needs a prior enclosing binding so
        // its in-block `nonlocal` is valid; the block overwrites this on its run
        for preinit in &preinits {
            fragments.push(Fragment::Lit(format!("{preinit} = None\n{indent}")));
        }
        // a block whose body awaits is a coroutine function; the callee it is
        // handed to awaits the call, the way it would any other async callback
        let async_prefix = if function.is_async { "async " } else { "" };
        fragments.push(Fragment::Lit(format!("{async_prefix}def ")));
        fragments.push(Fragment::Function(
            name,
            FunctionRecord::Block {
                of: signature_callee.range(),
            },
        ));
        fragments.push(Fragment::Lit(format!("({parameters}):")));
        // write-through declarations so block assignments update enclosing
        // bindings; spliced ahead of the suite so they precede every use
        if let Some(declarations) = declarations {
            fragments.push(Fragment::Lit(declarations));
        }
        let body = TextRange::new(colon + TextSize::from(1), stmt_range.end());
        fragments.push(Fragment::Src(body));
        // each captured `return` is an edit of its own rather than a split in the
        // passthrough above: a construct that spans one of them — an `if let`
        // chain, a `let ... else` — would belong to no single `Src` span and be
        // dropped, reaching the output unlowered
        for ret in &returns {
            self.edits
                .push((ret.range(), capture_return(ret, &ret_cell)));
        }
        fragments.push(Fragment::Lit(format!("\n{indent}")));
        match plain_call {
            // the block is added to the arguments in an edit of theirs, so whatever is written
            // around the call, or in place of its callee, is written around the block too
            Some(call) => {
                fragments.push(Fragment::Src(TextRange::new(
                    stmt_range.start(),
                    header_end,
                )));
                let arguments = &call.arguments;
                self.edits.push((
                    arguments.range(),
                    self.arguments_with_block(call, &trailing_argument, keyword.is_some()),
                ));
                self.edits.extend(lone_generator_edit(arguments));
            }
            None => {
                // call the expression itself; parenthesize anything that isn't
                // already a postfix-primary so precedence can't rebind the call
                let bare = matches!(callee, Expr::Name(_) | Expr::Attribute(_));
                if bare {
                    fragments.push(Fragment::Src(TextRange::new(
                        stmt_range.start(),
                        callee.range().end(),
                    )));
                    fragments.push(Fragment::Lit(format!("({trailing_argument})")));
                } else {
                    fragments.push(Fragment::Src(TextRange::new(
                        stmt_range.start(),
                        callee.range().start(),
                    )));
                    fragments.push(Fragment::Lit("(".to_owned()));
                    fragments.push(Fragment::Src(callee.range()));
                    fragments.push(Fragment::Lit(format!(")({trailing_argument})")));
                }
                fragments.push(Fragment::Lit(")".repeat(closing)));
            }
        }

        // basedpython: once the `once` block's call has run, return its captured
        // value to the enclosing function (an empty cell means it never returned)
        if !returns.is_empty() {
            let body_indent = function
                .body
                .first()
                .map(|stmt| line_indent(self.source, stmt.range().start()))
                .unwrap_or(indent);
            fragments.push(Fragment::Lit(format!(
                "\n{indent}if {ret_cell}:\n{body_indent}return {ret_cell}[0]"
            )));
        }

        self.edits.push((stmt_range, fragments));
    }
}

/// Splits the block body around each `return`, rewriting `return <expr>` to
/// `<cell>.append(<expr>); return` (and a bare `return` to `.append(None)`) so
/// the value lands in the enclosing function's cell while the block still exits
/// at that point. `returns` is in source order, so the cursor only moves forward.
/// The replacement for a `return` inside a `once` block: the value goes to the
/// cell the enclosing function reads it back from.
fn capture_return(ret: &StmtReturn, cell: &str) -> Vec<Fragment> {
    match &ret.value {
        Some(value) => vec![
            Fragment::Lit(format!("{cell}.append(")),
            Fragment::argument(value),
            Fragment::Lit("); return".to_owned()),
        ],
        None => vec![Fragment::Lit(format!("{cell}.append(None); return"))],
    }
}

impl<'ast> Visitor<'ast> for TrailingLambdaLower<'_, '_> {
    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        if let Stmt::FunctionDef(function) = stmt
            && function.is_trailing_lambda
        {
            let stmt_range = self.wrapper.take().unwrap_or_else(|| stmt.range());
            self.process(function, stmt_range);
        }
        let enclosing = std::mem::replace(&mut self.enclosing, stmt.range());
        walk_stmt(self, stmt);
        self.enclosing = enclosing;
    }

    fn visit_expr(&mut self, expr: &'ast Expr) {
        if let Expr::Statement(statement) = expr
            && statement.is_trailing_lambda()
        {
            self.wrapper = Some(self.enclosing);
        }
        walk_expr(self, expr);
    }
}

pub(crate) struct TrailingLambdaPass<'src> {
    source: &'src str,
    written: WrittenNames<'src>,
    sites: &'src super::call_site::CallSites<'src>,
}

impl<'src> TrailingLambdaPass<'src> {
    pub(crate) fn new(
        source: &'src str,
        written: WrittenNames<'src>,
        sites: &'src super::call_site::CallSites<'src>,
    ) -> Self {
        Self {
            source,
            written,
            sites,
        }
    }
}

impl TypeAwarePass for TrailingLambdaPass<'_> {
    fn run(&self, stmts: &[Stmt], types: &dyn TypeInfo, ctx: &mut PassContext) {
        let mut inner = TrailingLambdaLower {
            source: self.source,
            written: self.written,
            sites: self.sites,
            types,
            errors: Vec::new(),
            edits: Vec::new(),
            counter: 0,
            enclosing: TextRange::default(),
            wrapper: None,
        };
        for stmt in stmts {
            inner.visit_stmt(stmt);
        }
        ctx.template_edits.extend(inner.edits);
        ctx.errors.extend(inner.errors);
    }
}

#[cfg(test)]
mod tests {
    use indoc::indoc;

    use crate::{Config, transpile};

    fn check(input: &str) -> String {
        transpile(input, &Config::test_default()).unwrap()
    }

    #[test]
    fn a_declaration_inside_a_block_is_a_block_local() {
        // `let user` declares the block's own local: no `nonlocal` (python
        // rejects `nonlocal` on an annotated name), even though the enclosing
        // function binds `user` too
        let out = check(indoc! {"
            def run(once block: () -> None):
                block()

            def main(user: str) -> None:
                run:
                    let user = 1
                    print(user)
                print(user)
        "});
        assert!(!out.contains("nonlocal"), "got:\n{out}");
        assert!(
            out.contains("    def _trailing_lambda_0(it=None):\n        user: Final = 1"),
            "got:\n{out}"
        );
    }
    #[test]
    fn a_block_that_awaits_lowers_to_an_async_def() {
        // the block is a function of its own, so `await` in it makes *it* a
        // coroutine function; the `await` on the call stays where it was written
        let out = check(indoc! {"
            from collections.abc import Awaitable

            async def scope(name: str, once block: () -> Awaitable[None]):
                await block()

            async def main():
                await scope(\"db\"):
                    await scope(\"inner\"):
                        pass
        "});
        assert!(
            out.contains("async def _trailing_lambda_0(it=None):"),
            "got:\n{out}"
        );
        assert!(
            out.contains("await scope(\"db\", block=_trailing_lambda_0)"),
            "got:\n{out}"
        );
    }

    #[test]
    fn a_block_that_does_not_await_stays_a_plain_def() {
        let out = check(indoc! {"
            def f(a: (int) -> None):
                a(1)

            async def main():
                f:
                    print(it)
        "});
        assert!(
            out.contains("def _trailing_lambda_0(it=None):"),
            "got:\n{out}"
        );
        assert!(!out.contains("async def _trailing_lambda_0"), "got:\n{out}");
    }

    #[test]
    fn no_argument_call() {
        let out = check(indoc! {"
            def f(a: (int) -> None):
                a(1)

            f:
                print(it)
        "});
        assert!(
            out.contains("def _trailing_lambda_0(it=None):\n    print(it)"),
            "got:\n{out}"
        );
        assert!(out.contains("f(a=_trailing_lambda_0)"), "got:\n{out}");
    }

    #[test]
    fn bare_name_callee_without_parens() {
        let out = check(indoc! {"
            def f(a: (int) -> None):
                a(1)

            f:
                print(it)
        "});
        assert!(out.contains("\nf(a=_trailing_lambda_0)"), "got:\n{out}");
    }

    /// the callee's parameters and the block's place among them come from the extension's method,
    /// whose backing function takes the receiver first
    #[test]
    fn an_extension_method_with_arguments() {
        let out = check(
            "extension str:\n    def each(self, times: int, f: (str) -> None) -> None:\n        f(self)\n\n\"ab\".upper().each(2):\n    print(it)\n\"ab\".each(f=print, times=1)\n",
        );
        assert!(
            out.contains(
                "def _trailing_lambda_0(it=None):\n    print(it)\n_by_ext__str__each(\"ab\".upper(), 2, f=_trailing_lambda_0)\n"
            ),
            "{out}"
        );
        assert!(
            out.contains("_by_ext__str__each(\"ab\", f=print, times=1)\n"),
            "{out}"
        );
    }

    /// whether the block takes a receiver is up to the overload the call selects
    #[test]
    fn an_overloaded_callee_with_a_receiver() {
        let out = check(
            "from typing import overload\n\n@overload\ndef build(n: int, f: str.() -> object) -> None: ...\n@overload\ndef build(n: str, f: (str) -> object) -> None: ...\ndef build(n, f):\n    f(\"a\")\n\nbuild(1):\n    upper()\nbuild(\"b\"):\n    it.upper()\n",
        );
        assert!(
            out.contains("def _trailing_lambda_0(_by_self=None, it=None):\n    _by_self.upper()\n"),
            "{out}"
        );
        assert!(
            out.contains("def _trailing_lambda_1(it=None):\n    it.upper()\n"),
            "{out}"
        );
    }

    /// a parameter after which the callee takes more is filled by position, ahead of the keywords
    #[test]
    fn an_extension_method_with_a_positional_block_and_keywords() {
        let out = check(
            "extension str:\n    def each(self, f: (str) -> None, **opts: int) -> None:\n        f(self)\n\n\"ab\".each(times=2, more=(3)):\n    print(it)\n",
        );
        assert!(
            out.contains("_by_ext__str__each(\"ab\", _trailing_lambda_0, times=2, more=(3))\n"),
            "{out}"
        );
    }

    /// a block inside the block of an extension method's call, and one as a value
    #[test]
    fn extension_method_blocks_nest() {
        let out = check(
            "extension str:\n    def each(self, times: int, f: (str) -> None) -> int:\n        f(self)\n        return times\n\nn = \"a\".each(1):\n    \"b\".each(times=2):\n        print(it)\n",
        );
        assert!(
            out.contains("n = _by_ext__str__each(\"a\", 1, f=_trailing_lambda_0)\n"),
            "{out}"
        );
        assert!(
            out.contains("    _by_ext__str__each(\"b\", times=2, f=_trailing_lambda_1)\n"),
            "{out}"
        );
    }

    /// a generator expression has to be parenthesized beside the block
    #[test]
    fn a_generator_argument() {
        let out = check(
            "def f(xs: object, a: (int) -> None):\n    a(1)\n\nextension str:\n    def each(self, xs: object, a: (int) -> None):\n        a(1)\n\nf(x for x in [1]):\n    print(it)\n\"s\".each(x for x in [1]):\n    print(it)\n",
        );
        assert!(
            out.contains("\nf((x for x in [1]), a=_trailing_lambda_0)\n"),
            "{out}"
        );
        assert!(
            out.contains("\n_by_ext__str__each(\"s\", (x for x in [1]), a=_trailing_lambda_1)\n"),
            "{out}"
        );
    }

    /// `context` arguments are written among the call's own, and the block with both
    #[test]
    fn a_block_beside_context_arguments() {
        let out = check(indoc! {r#"
            context cfg = 3

            def f(n: int = 1, a: (int) -> None, context cfg: int):
                a(cfg)

            extension str:
                def each(self, n: int = 1, a: (int) -> None, context cfg: int):
                    a(cfg)

            f():
                print(it)
            f(2,):
                print(it)
            "s".each():
                print(it)
            "s".each(2,):
                print(it)
        "#});
        for written in [
            "\nf(cfg=cfg, a=_trailing_lambda_0)\n",
            "\nf(2, cfg=cfg, a=_trailing_lambda_1)\n",
            "\n_by_ext__str__each(\"s\", cfg=cfg, a=_trailing_lambda_2)\n",
            "\n_by_ext__str__each(\"s\", 2, cfg=cfg, a=_trailing_lambda_3)\n",
        ] {
            assert!(out.contains(written), "{written} in {out}");
        }
    }

    #[test]
    fn existing_arguments_are_kept() {
        let out = check(indoc! {"
            def f(x: int, a: (int) -> None):
                a(x)

            f(2):
                print(it)
        "});
        assert!(out.contains("f(2, a=_trailing_lambda_0)"), "got:\n{out}");
    }

    #[test]
    fn defaulted_parameter_before_lambda() {
        // the user-facing shape from the docs: `x` keeps its default when the
        // trailing lambda binds the last parameter by keyword
        let out = check(indoc! {"
            def f(x: int = 1, a: (int) -> str):
                a(x)

            f:
                print(it)

            f(2):
                print(it)
        "});
        assert!(
            out.contains("def f(x: int = 1, a: Callable[[int], str] = _MISSING):"),
            "got:\n{out}"
        );
        assert!(out.contains("f(a=_trailing_lambda_0)"), "got:\n{out}");
        assert!(out.contains("f(2, a=_trailing_lambda_1)"), "got:\n{out}");
    }

    #[test]
    fn block_as_an_assignment_value() {
        let out = check(indoc! {"
            def f(x: int, a: (int) -> None) -> str:
                a(x)
                return \"done\"

            result = f(2):
                print(it)
        "});
        assert!(
            out.contains("def _trailing_lambda_0(it=None):\n    print(it)"),
            "got:\n{out}"
        );
        assert!(
            out.contains("result = f(2, a=_trailing_lambda_0)"),
            "got:\n{out}"
        );
    }

    #[test]
    fn bare_callee_as_an_assignment_value() {
        // the callee is wrapped in a call of its own, so the `def` has to be
        // hoisted in front of the whole assignment, not just the callee
        let out = check(indoc! {"
            def f(a: (int) -> None) -> str:
                a(1)
                return \"done\"

            result: str = f:
                print(it)
        "});
        assert!(
            out.contains("def _trailing_lambda_0(it=None):\n    print(it)\nresult: str = f(a=_trailing_lambda_0)"),
            "got:\n{out}"
        );
    }

    /// a declaration takes a block as its value like any assignment does, and
    /// its own lowering still applies around the call the block stands for. each
    /// shape below is a separate parser path, so they are checked together rather
    /// than left to drift apart. the trailing `print` catches a declaration that
    /// swallows the newline its block already consumed
    #[test]
    fn block_as_a_declaration_value() {
        // a module-level `private` variable is emitted under `_result`, and so is
        // the `print` that reads it
        for (declaration, lowered, read) in [
            ("let result", "result: Final", "result"),
            ("let result: str", "result: Final[str]", "result"),
            ("final result: str", "result: Final[str]", "result"),
            ("var result", "result", "result"),
            ("private result: str", "_result: str", "_result"),
        ] {
            let out = check(&format!(
                "def f(a: (int) -> None) -> str:\n    a(1)\n    return \"done\"\n\n{declaration} = f:\n    print(it)\nprint(result)\n"
            ));
            assert!(
                out.contains(&format!(
                    "def _trailing_lambda_0(it=None):\n    print(it)\n{lowered} = f(a=_trailing_lambda_0)\nprint({read})"
                )),
                "`{declaration}`, got:\n{out}"
            );
        }
    }

    #[test]
    fn assignment_value_block_is_indented_with_its_statement() {
        let out = check(indoc! {"
            def f(a: (int) -> None) -> int:
                a(1)
                return 1

            def outer() -> int:
                total = 0
                result = f:
                    total = it
                return result + total
        "});
        assert!(
            out.contains(
                "    def _trailing_lambda_0(it=None):\n        nonlocal total\n        total = it\n    result = f(a=_trailing_lambda_0)"
            ),
            "got:\n{out}"
        );
    }

    #[test]
    fn nested_block_as_an_assignment_value() {
        let out = check(indoc! {"
            def g(a: (int) -> None) -> int:
                a(0)
                return 1

            outer = g:
                inner = g:
                    print(it)
        "});
        assert!(
            out.contains("    def _trailing_lambda_1(it=None):\n        print(it)"),
            "got:\n{out}"
        );
        assert!(
            out.contains("    inner = g(a=_trailing_lambda_1)"),
            "got:\n{out}"
        );
        assert!(
            out.contains("\nouter = g(a=_trailing_lambda_0)"),
            "got:\n{out}"
        );
    }

    #[test]
    fn parenthesized_callee_as_an_assignment_value() {
        // a callee that isn't a postfix-primary is wrapped in parentheses before
        // it is called, so the assignment's own prefix has to stay outside them
        let out = check(indoc! {"
            from somewhere import a, b

            result = a or b:
                print(it)
        "});
        assert!(
            out.contains("result = (a or b)(_trailing_lambda_0)"),
            "got:\n{out}"
        );
    }

    #[test]
    fn once_block_return_as_an_assignment_value() {
        // the enclosing function's re-return goes after the assignment, not
        // between the `def` and it
        let out = check(indoc! {"
            def each(items: list[int], once fn: (int) -> None) -> str:
                fn(items[0])
                return \"done\"

            def find(items: list[int]) -> int:
                label = each(items):
                    return it
                print(label)
                return -1
        "});
        assert!(
            out.contains(
                "    label = each(items, fn=_trailing_lambda_0)\n    if _trailing_lambda_0_return:\n        return _trailing_lambda_0_return[0]"
            ),
            "got:\n{out}"
        );
    }

    #[test]
    fn unknown_callee_appends_positionally() {
        let out = check(indoc! {"
            from somewhere import f

            f(2):
                print(it)
        "});
        assert!(out.contains("f(2, _trailing_lambda_0)"), "got:\n{out}");
    }

    #[test]
    fn positional_fallback_precedes_keywords() {
        // with keyword arguments in the call, a positional append after them
        // would be invalid python — the lambda goes before the first keyword
        let out = check(indoc! {"
            from somewhere import f

            f(1, x=2):
                print(it)
        "});
        assert!(out.contains("f(1, _trailing_lambda_0, x=2)"), "got:\n{out}");
    }

    #[test]
    fn an_ast_pass_inside_the_body_keeps_the_template_lowering() {
        // `typeof` is rewritten in the syntax tree, and only the node it rewrote is
        // printed from there, so the block keeps the template lowering and its
        // keyword binding
        let out = check(indoc! {"
            def f(a: (int) -> None):
                a(1)

            f:
                x: typeof(1) = 1
                print(x, it)
        "});
        assert!(
            out.contains("def _trailing_lambda_0(it=None):"),
            "got:\n{out}"
        );
        assert!(out.contains("f(a=_trailing_lambda_0)"), "got:\n{out}");
        assert!(out.contains("x: TypeOf[1] = 1"), "got:\n{out}");
    }

    /// a typed lambda lowers by deleting its basedpython surface (see
    /// [`typed_lambda`](super::typed_lambda)), leaving the statement's source in
    /// place, so the block keeps the template lowering and its keyword binding
    #[test]
    fn typed_lambda_inside_body_keeps_the_template_lowering() {
        let out = check(indoc! {"
            def f(a: (int) -> None):
                a(1)

            f:
                g = lambda (x: int): x
                print(g(it))
        "});
        assert!(
            out.contains("def _trailing_lambda_0(it=None):"),
            "got:\n{out}"
        );
        assert!(out.contains("f(a=_trailing_lambda_0)"), "got:\n{out}");
        assert!(out.contains("g = lambda x: x"), "got:\n{out}");
    }

    #[test]
    fn trailing_comma_call() {
        let out = check(indoc! {"
            def f(x: int, a: (int) -> None):
                a(x)

            f(2,):
                print(it)
        "});
        assert!(out.contains("f(2, a=_trailing_lambda_0)"), "got:\n{out}");
    }

    #[test]
    fn nested_in_function_body() {
        let out = check(indoc! {"
            def g(a: (int) -> None):
                a(0)

            def outer():
                g:
                    print(it)
        "});
        assert!(
            out.contains(
                "    def _trailing_lambda_0(it=None):\n        print(it)\n    g(a=_trailing_lambda_0)"
            ),
            "got:\n{out}"
        );
    }

    #[test]
    fn nested_trailing_lambdas_compose() {
        let out = check(indoc! {"
            def g(a: (int) -> None):
                a(0)

            g:
                g:
                    print(it)
        "});
        assert!(
            out.contains("def _trailing_lambda_1(it=None):\n        print(it)"),
            "got:\n{out}"
        );
        assert!(out.contains("    g(a=_trailing_lambda_1)"), "got:\n{out}");
        assert!(out.contains("\ng(a=_trailing_lambda_0)"), "got:\n{out}");
    }

    #[test]
    fn comments_survive() {
        let out = check(indoc! {"
            def f(a: (int) -> None):
                a(1)

            f:  # header note
                # body note
                print(it)
        "});
        assert!(
            out.contains("def _trailing_lambda_0(it=None):  # header note"),
            "got:\n{out}"
        );
        assert!(out.contains("    # body note"), "got:\n{out}");
    }

    #[test]
    fn method_callee() {
        let out = check(indoc! {"
            class C:
                def run(self, a: (int) -> None):
                    a(1)

            C().run:
                print(it)
        "});
        assert!(out.contains("C().run(a=_trailing_lambda_0)"), "got:\n{out}");
    }

    #[test]
    fn user_binding_collision_avoided() {
        let out = check(indoc! {"
            _trailing_lambda_0 = 1

            def f(a: (int) -> None):
                a(1)

            f:
                print(it)
        "});
        assert!(
            out.contains("def _trailing_lambda_1(it=None):"),
            "got:\n{out}"
        );
        assert!(out.contains("f(a=_trailing_lambda_1)"), "got:\n{out}");
    }

    #[test]
    fn assignment_captures_module_binding_as_global() {
        // a block assignment to a module-level name writes through via `global`
        let out = check(indoc! {"
            def f(fn: () -> None):
                fn()

            a: int = 1
            f:
                a = 2
        "});
        assert!(
            out.contains("def _trailing_lambda_0(it=None):\n    global a\n    a = 2"),
            "got:\n{out}"
        );
    }

    #[test]
    fn assignment_captures_enclosing_function_as_nonlocal() {
        // a block assignment to an enclosing function's local writes through via
        // `nonlocal`
        let out = check(indoc! {"
            def f(fn: () -> None):
                fn()

            def outer():
                b = 1
                f:
                    b = 2
        "});
        assert!(
            out.contains("    def _trailing_lambda_0(it=None):\n        nonlocal b\n        b = 2"),
            "got:\n{out}"
        );
    }

    #[test]
    fn new_local_in_block_is_not_captured() {
        // a name bound in no enclosing scope stays a plain block local
        let out = check(indoc! {"
            def f(fn: () -> None):
                fn()

            a: int = 1
            f:
                fresh = a
        "});
        assert!(!out.contains("global fresh"), "got:\n{out}");
        assert!(!out.contains("nonlocal fresh"), "got:\n{out}");
    }

    #[test]
    fn attribute_target_does_not_capture_root() {
        // `obj.x = …` rebinds no name, so the root `obj` gets no declaration
        let out = check(indoc! {"
            def f(fn: () -> None):
                fn()

            class C:
                x: int = 0

            obj: C = C()
            f:
                obj.x = 1
        "});
        assert!(!out.contains("global obj"), "got:\n{out}");
        assert!(!out.contains("nonlocal"), "got:\n{out}");
    }

    #[test]
    fn coalesce_inside_arguments_composes() {
        let out = check(indoc! {"
            def f(x: int | None, a: (int | None) -> None):
                a(x)

            y: int? = None
            f(y ?? 3):
                print(it)
        "});
        assert!(
            out.contains("f(y if y is not None else 3, a=_trailing_lambda_0)"),
            "got:\n{out}"
        );
    }

    #[test]
    fn once_block_return_targets_enclosing_function() {
        // a `once` block runs exactly once, so its `return` propagates to the
        // enclosing function via a list cell filled inside the block
        let out = check(indoc! {"
            def each(items: list[int], once fn: (int) -> None):
                fn(items[0])

            def find(items: list[int]) -> int:
                each(items):
                    return it
                return -1
        "});
        assert!(
            out.contains("_trailing_lambda_0_return = []"),
            "got:\n{out}"
        );
        assert!(
            out.contains("_trailing_lambda_0_return.append(it); return"),
            "got:\n{out}"
        );
        assert!(
            out.contains(
                "    if _trailing_lambda_0_return:\n        return _trailing_lambda_0_return[0]"
            ),
            "got:\n{out}"
        );
    }

    #[test]
    fn once_block_without_return_is_unchanged() {
        // no `return` in the block means no cell / propagation
        let out = check(indoc! {"
            def run(once fn: () -> None):
                fn()

            x: int = 1
            run:
                x = 2
        "});
        assert!(!out.contains("_return = []"), "got:\n{out}");
        assert!(!out.contains(".append("), "got:\n{out}");
        assert!(
            out.contains("def _trailing_lambda_0(it=None):"),
            "got:\n{out}"
        );
    }

    #[test]
    fn once_block_fresh_binding_survives_via_nonlocal_preinit() {
        // a `once` block's new binding survives; inside a function it becomes a
        // `nonlocal` with a pre-init so the declaration is valid
        let out = check(indoc! {"
            def run(once fn: () -> None):
                fn()

            def main():
                run:
                    fresh = 9
        "});
        assert!(out.contains("    fresh = None\n"), "got:\n{out}");
        assert!(out.contains("        nonlocal fresh\n"), "got:\n{out}");
    }

    #[test]
    fn once_block_fresh_binding_at_module_uses_global() {
        // at module scope the fresh binding is a `global` — no pre-init needed
        let out = check(indoc! {"
            def run(once fn: () -> None):
                fn()

            run:
                top = 7
        "});
        assert!(out.contains("global top"), "got:\n{out}");
        assert!(!out.contains("top = None"), "got:\n{out}");
    }

    #[test]
    fn non_once_block_fresh_binding_is_not_captured() {
        // a non-`once` block's new binding is not (yet) leaked, so no capture
        let out = check(indoc! {"
            def run(fn: () -> None):
                fn()

            def main():
                run:
                    fresh = 9
        "});
        assert!(!out.contains("nonlocal fresh"), "got:\n{out}");
        assert!(!out.contains("fresh = None"), "got:\n{out}");
    }
}
