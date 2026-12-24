//! Lowering for statement expressions.
//!
//! A statement expression is a compound statement standing where a value is
//! expected:
//!
//! ```text
//! a = match command:
//!     case "up":
//!         1
//!     case "down":
//!         -1
//! ```
//!
//! The statement already sits at the tail of the line it appears on — the parser
//! rejects it anywhere else — so lowering is a matter of moving the assignment
//! from in front of the statement to after it, and writing each of the
//! statement's value positions into the temporary that replaces it:
//!
//! ```text
//! match command:
//!     case "up":
//!         __by_stmt_expr_0__ = 1
//!     case "down":
//!         __by_stmt_expr_0__ = -1
//! a = __by_stmt_expr_0__
//! ```
//!
//! `break <value>` becomes an assignment followed by a bare `break`; the loop's
//! `else` clause supplies the value when it completes without breaking.
//!
//! `raise` and `return` carry no suite and never produce a value, so they lower
//! to themselves. They are also allowed inside the operators that *choose*
//! between operands — `and`, `or`, `??` and the conditional expression — which
//! do need restructuring, because there the diverging branch is conditional:
//!
//! ```text
//! v = table.get(k) ?? raise KeyError(k)
//! ```
//!
//! ```text
//! __by_stmt_expr_0__ = table.get(k)
//! if __by_stmt_expr_0__ is None:
//!     raise KeyError(k)
//! v = __by_stmt_expr_0__
//! ```
//!
//! a `raise` anywhere else — a call's argument, a condition, a lambda's body — has
//! to raise partway through an expression, which only a call can do from inside one:
//!
//! ```text
//! print(raise TypeError)
//! ```
//!
//! ```text
//! print(_by_raise(TypeError))
//! ```
//!
//! Every rewrite keeps operand source as [`Fragment::Src`] passthrough spans, so
//! lowerings nested inside a branch — and the comments in it — survive.

use ruff_python_ast::PythonVersion;
use ruff_python_ast::helpers::{StatementExpressionValue, statement_expression_values};
use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{
    BoolOp, Expr, ExprStatement, ModModule, Operator, Stmt, StmtBreak, StmtRaise,
};
use ruff_text_size::{Ranged, TextRange, TextSize};
use std::collections::{HashMap, HashSet};

use super::ast_driver::{AstPass, Fragment, PassContext};
use super::operand::Operand;
use super::repeated_underscore::WrittenNames;
use super::source_util::{
    line_indent, line_start, parenthesized_value_range, temporary_name, value_separator_start,
};
use crate::functions::FunctionRecord;

pub(crate) struct StatementExpressionPass<'src> {
    source: &'src str,
    min_version: PythonVersion,
}

impl<'src> StatementExpressionPass<'src> {
    pub(crate) fn new(source: &'src str, min_version: PythonVersion) -> Self {
        Self {
            source,
            min_version,
        }
    }
}

impl AstPass for StatementExpressionPass<'_> {
    fn lowering(&self) -> Option<super::ast_driver::Lowering> {
        Some(super::ast_driver::Lowering::StatementExpression)
    }

    /// a `??` whose fallback is a statement (`?? break`, `?? raise …`) is written as the
    /// suite that runs it
    fn subsumes(&self) -> &'static [super::ast_driver::Lowering] {
        &[super::ast_driver::Lowering::NoneCoalesce]
    }

    fn run(&self, module: &mut ModModule, ctx: &mut PassContext) {
        let mut misplaced = Vec::new();
        let mut lower = Lower {
            source: self.source,
            min_version: self.min_version,
            no_case_matched: false,
            counter: 0,
            claimed_breaks: HashSet::new(),
            tail_statements: HashSet::new(),
            def_names: HashMap::new(),
            branch_temps: HashMap::new(),
            raises_in_expression: false,
            class_bodies: Vec::new(),
            misplaced: Vec::new(),
            text_edits: Vec::new(),
            template_edits: Vec::new(),
        };
        for stmt in &module.body {
            lower.visit_stmt(stmt);
        }
        if lower.raises_in_expression {
            ctx.runtime.insert(crate::runtime::RAISE);
        }
        if lower.no_case_matched {
            ctx.runtime.insert(crate::runtime::NO_CASE_MATCHED);
        }
        // a `break <value>` whose loop is not a statement expression has nothing
        // to write the value into (ty reports it as `DiscardedBreakValue`). the
        // value still has to be evaluated, so it becomes a statement of its own
        // rather than being dropped
        let mut orphans = Vec::new();
        collect_all_value_breaks(&module.body, &mut orphans);
        for break_stmt in orphans {
            if lower.claimed_breaks.contains(&break_stmt.range) {
                continue;
            }
            lower.emit_break(break_stmt, None);
        }
        misplaced.append(&mut lower.misplaced);
        if !misplaced.is_empty() {
            // the parser rejects these, so reaching here means its rule and this
            // pass have drifted apart. refuse rather than emit broken python
            ctx.errors.extend(misplaced);
            return;
        }
        ctx.text_edits.extend(lower.text_edits);
        ctx.template_edits.extend(lower.template_edits);
    }
}

struct Lower<'src> {
    source: &'src str,
    min_version: PythonVersion,
    no_case_matched: bool,
    /// monotonic across the file so sibling statement expressions get distinct
    /// temporaries — nesting means several can be live at once
    counter: usize,
    /// ranges of the `break <value>` statements a statement expression claimed
    claimed_breaks: HashSet<TextRange>,
    /// ranges of the statement expressions at the tail of their statement, which stay statements
    tail_statements: HashSet<TextRange>,
    /// the name each anonymous `def` written as a branch's value is defined under: the
    /// temporary of the statement expression it is the value of
    def_names: HashMap<TextRange, String>,
    /// the temporary each branch's value that is itself restructured is assigned to, by the
    /// range of the value: the temporary of the statement expression it is the value of
    branch_temps: HashMap<TextRange, String>,
    /// whether a `raise` was written as a call to the runtime's helper
    raises_in_expression: bool,
    /// for each enclosing class or function body, whether it is a class body
    class_bodies: Vec<bool>,
    /// statement expressions this pass cannot place (see [`AstPass::run`])
    misplaced: Vec<String>,
    text_edits: Vec<(TextRange, String)>,
    template_edits: Vec<(TextRange, Vec<Fragment>)>,
}

impl<'ast> Visitor<'ast> for Lower<'_> {
    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        if let Some(tail) = tail_expression(stmt) {
            let tail_statements = tail_statements(tail);
            if !tail_statements.is_empty() {
                self.tail_statements.extend(tail_statements);
                self.lower_statement(stmt, tail);
            }
        }

        // descend regardless: the suites of a statement expression, like every
        // other body, may hold statement expressions of their own
        let body = match stmt {
            Stmt::ClassDef(_) => Some(true),
            Stmt::FunctionDef(_) => Some(false),
            _ => None,
        };
        if let Some(is_class) = body {
            self.class_bodies.push(is_class);
        }
        walk_stmt(self, stmt);
        if body.is_some() {
            self.class_bodies.pop();
        }
    }

    fn visit_expr(&mut self, expr: &'ast Expr) {
        if let Expr::Statement(statement) = expr
            && let Stmt::Raise(raise) = &*statement.stmt
            && !self.tail_statements.contains(&statement.range)
        {
            self.emit_raise_call(raise);
        }
        walk_expr(self, expr);
    }
}

impl Lower<'_> {
    /// rewrites a `raise` in the middle of an expression into a call of the runtime's helper,
    /// as one edit over the `raise` that keeps the source of its operands, so that whatever
    /// lowers inside them composes with it and whatever moves the `raise` moves all of it
    fn emit_raise_call(&mut self, raise: &StmtRaise) {
        self.raises_in_expression = true;
        let helper = crate::runtime::RAISE.name();
        let Some(exception) = &raise.exc else {
            self.text_edits.push((raise.range, format!("{helper}()")));
            return;
        };
        let exception_range =
            parenthesized_value_range(self.source, exception.range(), raise.range.start());
        let mut fragments = vec![
            Fragment::Lit(format!("{helper}(")),
            Fragment::Src(exception_range),
        ];
        if let Some(cause) = &raise.cause {
            let cause_range =
                parenthesized_value_range(self.source, cause.range(), exception_range.end());
            fragments.push(Fragment::Lit(", ".to_owned()));
            fragments.push(Fragment::Src(cause_range));
        }
        fragments.push(Fragment::Lit(")".to_owned()));
        self.template_edits.push((raise.range, fragments));
    }

    fn next_temp(&mut self) -> String {
        let name = temporary_name(WrittenNames::new(self.source), "stmt_expr", self.counter);
        self.counter += 1;
        name
    }

    /// Rewrites `stmt`, whose value expression `tail` holds a statement
    /// expression.
    fn lower_statement(&mut self, stmt: &Stmt, tail: &Expr) {
        let indent = line_indent(self.source, stmt.range().start()).to_string();

        // the statement expression's suite continues the line the statement starts
        // on, so nothing may precede it there
        if matches!(tail, Expr::Statement(_))
            && usize::from(stmt.range().start())
                != usize::from(line_start(self.source, stmt.range().start())) + indent.len()
        {
            self.misplaced.push(
                "a statement expression with a suite must be the first statement on its line"
                    .to_string(),
            );
            return;
        }

        let temp = self.next_temp();

        let mut fragments = Vec::new();
        if let Expr::Statement(statement) = tail {
            self.emit_root(statement, stmt, tail, &temp, &indent, &mut fragments);
        } else {
            Self::emit_value(tail, &temp, &indent, &mut fragments);
            // the replaced range starts after the line's existing indentation,
            // so the first emitted line must not repeat it
            if let Some(Fragment::Lit(first)) = fragments.first_mut()
                && let Some(rest) = first.strip_prefix(&indent)
            {
                *first = rest.to_string();
            }
            if let Some(branch) = self.branch_temps.remove(&tail.range()) {
                fragments.push(Fragment::Lit(format!("\n{indent}{branch} = {temp}")));
            } else {
                self.push_prefix(stmt, tail, &temp, &indent, &mut fragments);
            }
        }
        // a temporary left in a class body would be one of its members
        if self.class_bodies.last() == Some(&true) {
            fragments.push(Fragment::Lit(format!("\n{indent}del {temp}")));
        }
        self.template_edits.push((stmt.range(), fragments));
    }

    /// Emits a statement whose value *is* a statement expression: the statement
    /// stays where it is, its value positions are redirected into `temp`, and
    /// the assignment moves below it.
    fn emit_root(
        &mut self,
        statement: &ExprStatement,
        stmt: &Stmt,
        tail: &Expr,
        temp: &str,
        indent: &str,
        out: &mut Vec<Fragment>,
    ) {
        // an anonymous `def` is the function it defines: it takes the temporary as
        // its name, and the statement reads it as its value
        //
        // one written as a branch's value is defined under the temporary of the statement
        // expression it is the value of, and one written as a statement of its own has no
        // value to read
        if let Some(function) = statement.anonymous_function() {
            let name = self
                .def_names
                .remove(&statement.range)
                .unwrap_or_else(|| temp.to_owned());
            let keyword = TextRange::new(function.range.start(), function.name.range.start());
            let signature_start = function.type_params.as_deref().map_or_else(
                || function.parameters.range.start(),
                |type_params| type_params.range.start(),
            );
            out.push(Fragment::Src(keyword));
            out.push(Fragment::Lit(" ".to_owned()));
            out.push(Fragment::Function(
                name,
                FunctionRecord::Block { of: keyword },
            ));
            out.push(Fragment::Src(TextRange::new(
                signature_start,
                statement.range.end(),
            )));
            if !matches!(stmt, Stmt::Expr(_)) {
                self.push_prefix(stmt, tail, temp, indent, out);
            }
            return;
        }

        let values = self.redirect_values(&statement.stmt, temp);
        let mut closing = String::new();
        if values > 0 {
            self.close_matches(&statement.stmt, statement.range.end(), &mut closing);
        }
        out.push(Fragment::Src(statement.range));
        if !closing.is_empty() {
            out.push(Fragment::Lit(closing));
        }

        // with no value position there is nothing to read: `raise` and `return`
        // never complete, and neither does a statement whose every branch
        // diverges. (a statement that reaches its end without a value is
        // `non-exhaustive-statement-expression`, which ty has already reported)
        if values > 0 {
            self.push_prefix(stmt, tail, temp, indent, out);
        }
    }

    /// gives each `match` in a value position of `stmt` that has no case for everything a last
    /// case that says what went wrong: with none, a value the checker ruled out runs past the
    /// `match` and fails on reading the temporary it never assigned
    ///
    /// a case added where the statement expression ends goes in `closing`, since an edit there
    /// lands past the source the statement is written from, and an inner `match`'s goes first
    fn close_matches(&mut self, stmt: &Stmt, end: ruff_text_size::TextSize, closing: &mut String) {
        let tails: Vec<&[Stmt]> = match stmt {
            Stmt::Match(statement) => statement.cases.iter().map(|case| &*case.body).collect(),
            Stmt::If(statement) => std::iter::once(&*statement.body)
                .chain(
                    statement
                        .elif_else_clauses
                        .iter()
                        .map(|clause| &*clause.body),
                )
                .collect(),
            Stmt::For(statement) => vec![&*statement.orelse],
            Stmt::While(statement) => vec![&*statement.orelse],
            Stmt::Try(statement) => {
                let handlers = statement.handlers.iter().map(|handler| {
                    let ruff_python_ast::ExceptHandler::ExceptHandler(handler) = handler;
                    &*handler.body
                });
                let body = if statement.orelse.is_empty() {
                    &*statement.body
                } else {
                    &*statement.orelse
                };
                std::iter::once(body).chain(handlers).collect()
            }
            _ => Vec::new(),
        };
        for tail in tails {
            if let Some(last) = tail.last() {
                self.close_matches(last, end, closing);
            }
        }
        let Stmt::Match(statement) = stmt else {
            return;
        };
        let covers_everything = statement
            .cases
            .iter()
            .any(|case| case.guard.is_none() && case.pattern.is_irrefutable());
        // below 3.10 a `match` is polyfilled, with its own account of a miss
        if covers_everything || self.min_version < PythonVersion::PY310 {
            return;
        }
        let Some(first) = statement.cases.first() else {
            return;
        };
        let indent = line_indent(self.source, first.range.start());
        let helper = crate::runtime::NO_CASE_MATCHED.name();
        let case = format!("\n{indent}case _:\n{indent}    {helper}()");
        self.no_case_matched = true;
        if statement.range.end() == end {
            closing.push_str(&case);
        } else {
            self.text_edits
                .push((TextRange::empty(statement.range.end()), case));
        }
    }

    /// Redirects each of `stmt`'s value positions into `temp`, as minimal edits
    /// inside the statement's own source so that they compose with whatever else
    /// lowers inside its branches.
    fn redirect_values(&mut self, stmt: &Stmt, temp: &str) -> usize {
        let values = statement_expression_values(stmt);
        for &value in &values {
            match value {
                StatementExpressionValue::Tail(_, Expr::Statement(statement))
                    if statement.anonymous_function().is_some() =>
                {
                    self.def_names.insert(statement.range, temp.to_owned());
                }
                // `x ?? raise` is computed by several statements, so what is assigned is
                // the temporary they leave it in, below them
                StatementExpressionValue::Tail(_, value)
                    if !value.is_statement_expr() && !tail_statements(value).is_empty() =>
                {
                    self.branch_temps.insert(value.range(), temp.to_owned());
                }
                StatementExpressionValue::Tail(tail, _) => {
                    // anchored to the statement, not the expression: an
                    // expression's range stops inside any parentheses around it,
                    // and `(temp = value)` reads as an anonymous named tuple
                    self.text_edits
                        .push((TextRange::empty(tail.range().start()), format!("{temp} = ")));
                }
                StatementExpressionValue::Break(break_stmt, _) => {
                    self.claimed_breaks.insert(break_stmt.range);
                    self.emit_break(break_stmt, Some(temp));
                }
            }
        }
        values.len()
    }

    /// Rewrites `break <value>` into the value — assigned to `temp`, or standing
    /// alone when nothing reads it — followed by a bare `break`.
    fn emit_break(&mut self, break_stmt: &StmtBreak, temp: Option<&str>) {
        let Some(value) = &break_stmt.value else {
            return;
        };
        let break_indent = line_indent(self.source, break_stmt.range.start()).to_string();
        let keyword_end = break_stmt.range.start() + TextSize::of("break");
        let value = parenthesized_value_range(self.source, value.range(), keyword_end);
        self.text_edits.push((
            TextRange::new(break_stmt.range.start(), value.start()),
            temp.map(|temp| format!("{temp} = ")).unwrap_or_default(),
        ));
        self.text_edits.push((
            TextRange::empty(break_stmt.range.end()),
            format!("\n{break_indent}break"),
        ));
    }

    /// Emits, on a line of its own, everything the statement says before its
    /// value — `a = `, `let a = `, `return ` — followed by `temp`.
    ///
    /// The prefix is emitted as a passthrough span rather than copied out as
    /// text, because a pass may be rewriting the prefix itself: a `let`
    /// declaration lowers by replacing `let a =` with `a: Final =`. The driver
    /// claims every edit inside a template's range and materializes only what
    /// the template's passthrough spans cover, so a prefix copied as text takes
    /// that rewrite down with it and the `let` reaches the output.
    ///
    /// The span runs all the way to the value, so that a rewrite of the whole
    /// prefix is contained by it. What separates the two — whitespace, an
    /// opening parenthesis, a line continuation — cannot be re-emitted verbatim
    /// (see [`value_separator_start`]), so it is normalised to a single space by
    /// an edit of its own. A prefix rewrite starts earlier and therefore wins
    /// over that edit under the driver's first-wins overlap rule, which is why
    /// no other pass has to know where this boundary lies.
    fn push_prefix(
        &mut self,
        stmt: &Stmt,
        tail: &Expr,
        temp: &str,
        indent: &str,
        out: &mut Vec<Fragment>,
    ) {
        // the span stops at the value's *written* start, parentheses included:
        // a group around the value is replaced by what is emitted above, so
        // re-emitting its `(` would leave it open — the matching `)` is inside
        // the replaced statement and does not reach the output
        let value_start =
            parenthesized_value_range(self.source, tail.range(), written_before_value(stmt))
                .start();
        let prefix = TextRange::new(stmt.range().start(), value_start);
        let separator = TextRange::new(value_separator_start(self.source, prefix), prefix.end());
        self.text_edits.push((separator, " ".to_owned()));
        out.push(Fragment::Lit(format!("\n{indent}")));
        out.push(Fragment::Src(prefix));
        out.push(Fragment::Lit(temp.to_owned()));
    }

    /// Emits the block that computes `expr` into `temp` at `indent`.
    fn emit_value(expr: &Expr, temp: &str, indent: &str, out: &mut Vec<Fragment>) {
        match expr {
            // only the diverging forms reach here: a form with a suite is always
            // the whole value expression and took [`Self::emit_root`]
            Expr::Statement(statement) => {
                out.push(Fragment::Lit(indent.to_string()));
                out.push(Fragment::Src(statement.range));
            }
            Expr::BoolOp(bool_op) => {
                // `a or b` short-circuits on a truthy `a`, so the later operands
                // run under progressively deeper guards
                let guard = match bool_op.op {
                    BoolOp::Or => "if not ",
                    BoolOp::And => "if ",
                };
                let mut inner = indent.to_string();
                for (index, value) in bool_op.values.iter().enumerate() {
                    if index > 0 {
                        out.push(Fragment::Lit(format!("\n{inner}{guard}{temp}:\n")));
                        inner.push_str("    ");
                    }
                    Self::emit_value(value, temp, &inner, out);
                }
            }
            Expr::If(if_expr) => {
                let inner = format!("{indent}    ");
                out.push(Fragment::Lit(format!("{indent}if ")));
                out.push(Fragment::Operand(Operand::header(&*if_expr.test)));
                out.push(Fragment::Lit(":\n".to_string()));
                Self::emit_value(&if_expr.body, temp, &inner, out);
                out.push(Fragment::Lit(format!("\n{indent}else:\n")));
                Self::emit_value(&if_expr.orelse, temp, &inner, out);
            }
            Expr::BinOp(bin_op) if matches!(bin_op.op, Operator::Coalesce) => {
                let inner = format!("{indent}    ");
                Self::emit_value(&bin_op.left, temp, indent, out);
                out.push(Fragment::Lit(format!("\n{indent}if {temp} is None:\n")));
                Self::emit_value(&bin_op.right, temp, &inner, out);
            }
            Expr::Named(named) => {
                Self::emit_value(&named.value, temp, indent, out);
                out.push(Fragment::Lit(format!("\n{indent}")));
                out.push(Fragment::Src(named.target.range()));
                out.push(Fragment::Lit(format!(" = {temp}")));
            }
            // an ordinary operand: evaluate it into the temporary
            _ => {
                out.push(Fragment::Lit(format!("{indent}{temp} = ")));
                out.push(Fragment::Operand(Operand::assigned(expr)));
            }
        }
    }
}

/// Where the scan for a value's own parentheses may start: the end of the last
/// node the statement wrote before its value, or the statement's start when it
/// wrote none. See [`parenthesized_value_range`].
fn written_before_value(stmt: &Stmt) -> ruff_text_size::TextSize {
    let written = match stmt {
        Stmt::Assign(assign) => assign.targets.last().map(Ranged::end),
        Stmt::AnnAssign(assign) => Some(assign.annotation.range().end()),
        Stmt::AugAssign(assign) => Some(assign.target.range().end()),
        // `return <value>` and a bare expression statement write nothing ahead
        // of the value but the keyword, which no string can hide in
        _ => None,
    };
    written.unwrap_or_else(|| stmt.range().start())
}

/// The expression whose value the statement takes on, if it has one.
fn tail_expression(stmt: &Stmt) -> Option<&Expr> {
    match stmt {
        Stmt::Assign(assign) => Some(&assign.value),
        Stmt::AnnAssign(assign) => assign.value.as_deref(),
        Stmt::AugAssign(assign) => Some(&assign.value),
        Stmt::Return(ret) => ret.value.as_deref(),
        Stmt::Expr(expr) => Some(&expr.value),
        _ => None,
    }
}

/// the ranges of the statement expressions in the positions [`Lower::emit_value`] writes as
/// statements: the value itself, and what the operators that choose between operands choose
fn tail_statements(expr: &Expr) -> Vec<TextRange> {
    fn collect(expr: &Expr, out: &mut Vec<TextRange>) {
        match expr {
            // a trailing lambda block needs no temporary: its value is the call it
            // stands for, which [`trailing_lambda`] emits in place
            //
            // [`trailing_lambda`]: super::trailing_lambda
            Expr::Statement(statement) if statement.is_trailing_lambda() => {}
            Expr::Statement(statement) => out.push(statement.range),
            Expr::BoolOp(bool_op) => {
                for value in &bool_op.values {
                    collect(value, out);
                }
            }
            Expr::If(if_expr) => {
                collect(&if_expr.body, out);
                collect(&if_expr.orelse, out);
            }
            Expr::BinOp(bin_op) if matches!(bin_op.op, Operator::Coalesce) => {
                collect(&bin_op.right, out);
            }
            Expr::Named(named) => collect(&named.value, out),
            _ => {}
        }
    }

    let mut out = Vec::new();
    collect(expr, &mut out);
    out
}

/// Whether this pass writes `stmt` as several statements.
pub(crate) fn is_restructured(stmt: &Stmt) -> bool {
    matches!(stmt, Stmt::Break(StmtBreak { value: Some(_), .. }))
        || tail_expression(stmt).is_some_and(|tail| !tail_statements(tail).is_empty())
}

/// Collects every `break <value>` anywhere in `body`, including inside nested
/// loops and nested function and class bodies.
fn collect_all_value_breaks<'a>(body: &'a [Stmt], out: &mut Vec<&'a StmtBreak>) {
    struct Finder<'a, 'b> {
        out: &'b mut Vec<&'a StmtBreak>,
    }

    impl<'a> Visitor<'a> for Finder<'a, '_> {
        fn visit_stmt(&mut self, stmt: &'a Stmt) {
            if let Stmt::Break(break_stmt) = stmt
                && break_stmt.value.is_some()
            {
                self.out.push(break_stmt);
            }
            walk_stmt(self, stmt);
        }
    }

    let mut finder = Finder { out };
    for stmt in body {
        finder.visit_stmt(stmt);
    }
}

#[cfg(test)]
mod tests {
    use indoc::indoc;

    use crate::{Config, PythonVersion, transpile};

    fn check(input: &str) -> String {
        transpile(input, &Config::test_default()).unwrap()
    }

    #[test]
    fn a_raise_in_a_parameter_default_moves_with_it() {
        let out = transpile(
            indoc! {"
                class E(Exception): ...
                def f(a=raise E) -> object:
                    return a
            "},
            &Config::test_default(),
        )
        .unwrap();
        assert!(out.contains("_by_raise(E)"), "{out}");
    }

    #[test]
    fn a_match_the_checker_found_exhaustive_says_so_when_a_value_gets_past_it() {
        let out = transpile(
            indoc! {r#"
                sealed class A
                class B(A)
                class C(A)
                def name(a: A, b: A) -> str:
                    return match a:
                        case B(): "b"
                        case C():
                            match b:
                                case B(): "cb"
                                case C(): "cc"
            "#},
            &Config::test_default(),
        )
        .unwrap();
        assert!(
            out.contains(indoc! {r#"
                def name(a: A, b: A) -> str:
                    match a:
                        case B(): __by_stmt_expr_0__ = "b"
                        case C():
                            match b:
                                case B(): __by_stmt_expr_0__ = "cb"
                                case C(): __by_stmt_expr_0__ = "cc"
                                case _:
                                    _by_no_case_matched()
                        case _:
                            _by_no_case_matched()
                    return __by_stmt_expr_0__
            "#}),
            "{out}"
        );
        assert!(out.contains("def _by_no_case_matched():"), "{out}");
    }

    #[test]
    fn match_expression() {
        let out = check(indoc! {r#"
            def f(command: str) -> int:
                direction = match command:
                    case "up":
                        1
                    case _:
                        0
                return direction
        "#});
        assert!(
            out.contains(indoc! {r#"
                def f(command: str) -> int:
                    match command:
                        case "up":
                            __by_stmt_expr_0__ = 1
                        case _:
                            __by_stmt_expr_0__ = 0
                    direction = __by_stmt_expr_0__
                    return direction
            "#}),
            "got:\n{out}"
        );
    }

    #[test]
    fn parenthesized_branch_value() {
        // the assignment goes ahead of the parentheses. inside them
        // `(__by_stmt_expr_0__ = ...)` is the anonymous named tuple value form, and
        // the branch silently lowered to a `NamedTuple` constructor instead
        let out = check(indoc! {"
            def f(c: bool) -> int:
                a = if c:
                    (1 + 2)
                else:
                    0
                return a
        "});
        assert!(
            out.contains(indoc! {"
                def f(c: bool) -> int:
                    if c:
                        __by_stmt_expr_0__ = (1 + 2)
                    else:
                        __by_stmt_expr_0__ = 0
                    a = __by_stmt_expr_0__
                    return a
            "}),
            "got:\n{out}"
        );
    }

    #[test]
    fn if_expression() {
        let out = check(indoc! {"
            def f(c: bool) -> int:
                a = if c:
                    1
                else:
                    2
                return a
        "});
        assert!(
            out.contains(indoc! {"
                def f(c: bool) -> int:
                    if c:
                        __by_stmt_expr_0__ = 1
                    else:
                        __by_stmt_expr_0__ = 2
                    a = __by_stmt_expr_0__
                    return a
            "}),
            "got:\n{out}"
        );
    }

    #[test]
    fn try_expression() {
        let out = check(indoc! {"
            def f(s: str) -> int:
                a = try:
                    s.index(\"=\")
                except ValueError:
                    0
                return a
        "});
        assert!(
            out.contains(indoc! {"
                def f(s: str) -> int:
                    try:
                        __by_stmt_expr_0__ = s.index(\"=\")
                    except ValueError:
                        __by_stmt_expr_0__ = 0
                    a = __by_stmt_expr_0__
                    return a
            "}),
            "got:\n{out}"
        );
    }

    #[test]
    fn try_expression_else_clause() {
        // the `else` clause runs once the `try` block has completed, so it is what
        // the statement produces there — the block's own last expression is not
        let out = check(indoc! {"
            def f(s: str) -> int:
                a = try:
                    at = s.index(\"=\")
                except ValueError:
                    0
                else:
                    at + 1
                return a
        "});
        assert!(
            out.contains(indoc! {"
                def f(s: str) -> int:
                    try:
                        at = s.index(\"=\")
                    except ValueError:
                        __by_stmt_expr_0__ = 0
                    else:
                        __by_stmt_expr_0__ = at + 1
                    a = __by_stmt_expr_0__
                    return a
            "}),
            "got:\n{out}"
        );
    }

    #[test]
    fn loop_break_value() {
        let out = check(indoc! {"
            def f(xs: list[int]) -> int:
                a = for x in xs:
                    if x:
                        break x
                else:
                    -1
                return a
        "});
        assert!(
            out.contains(indoc! {"
                def f(xs: list[int]) -> int:
                    for x in xs:
                        if x:
                            __by_stmt_expr_0__ = x
                            break
                    else:
                        __by_stmt_expr_0__ = -1
                    a = __by_stmt_expr_0__
            "}),
            "got:\n{out}"
        );
    }

    #[test]
    fn return_statement_takes_the_value() {
        let out = check(indoc! {"
            def f(c: bool) -> int:
                return if c:
                    1
                else:
                    2
        "});
        assert!(
            out.contains(indoc! {"
                def f(c: bool) -> int:
                    if c:
                        __by_stmt_expr_0__ = 1
                    else:
                        __by_stmt_expr_0__ = 2
                    return __by_stmt_expr_0__
            "}),
            "got:\n{out}"
        );
    }

    #[test]
    fn raise_in_a_call_argument() {
        let out = check("def f():\n    print(1, raise TypeError)\n");
        assert!(
            out.contains("print(1, _by_raise(TypeError))"),
            "got:\n{out}"
        );
    }

    #[test]
    fn raise_with_a_cause_and_parentheses() {
        let out = check("def f():\n    print(raise (A) from (B))\n");
        assert!(out.contains("print(_by_raise((A), (B)))"), "got:\n{out}");
    }

    #[test]
    fn bare_raise_in_a_call_argument() {
        let out = check("def f():\n    print(raise)\n");
        assert!(out.contains("print(_by_raise())"), "got:\n{out}");
    }

    #[test]
    fn raise_at_the_tail_stays_a_statement() {
        let out = check("def f(a):\n    return a or raise TypeError\n");
        assert!(!out.contains("_by_raise"), "got:\n{out}");
    }

    #[test]
    fn raise_nested_under_a_choosing_operator_is_a_call() {
        let out = check("def f(a):\n    return a ?? g(raise TypeError)\n");
        assert!(out.contains("g(_by_raise(TypeError))"), "got:\n{out}");
    }

    #[test]
    fn coalesce_with_raise() {
        let out = check(indoc! {r#"
            def f(table: dict[str, int], k: str) -> int:
                v = table.get(k) ?? raise KeyError(k)
                return v
        "#});
        assert!(
            out.contains(indoc! {"
                def f(table: dict[str, int], k: str) -> int:
                    __by_stmt_expr_0__ = table.get(k)
                    if __by_stmt_expr_0__ is None:
                        raise KeyError(k)
                    v = __by_stmt_expr_0__
            "}),
            "got:\n{out}"
        );
    }

    #[test]
    fn coalesce_with_continue() {
        let out = check(indoc! {r#"
            def f(items: list[int | None]) -> int:
                total = 0
                for item in items:
                    one = item ?? continue
                    total += one
                return total
        "#});
        assert!(
            out.contains(indoc! {"
                def f(items: list[int | None]) -> int:
                    total = 0
                    for item in items:
                        __by_stmt_expr_0__ = item
                        if __by_stmt_expr_0__ is None:
                            continue
                        one = __by_stmt_expr_0__
            "}),
            "got:\n{out}"
        );
    }

    /// the branch's value is what the operators leave, not their first operand
    #[test]
    fn a_choosing_operator_as_a_branch_value() {
        let out = transpile(
            indoc! {"
                def f(c: bool, x: int, y: int) -> int:
                    a = if c:
                        x or y or raise ValueError()
                    else:
                        3
                    return a
            "},
            &Config::test_default(),
        )
        .unwrap();
        assert!(
            out.contains(
                indoc! {"
                |    if c:
                |        __by_stmt_expr_1__ = x
                |        if not __by_stmt_expr_1__:
                |            __by_stmt_expr_1__ = y
                |            if not __by_stmt_expr_1__:
                |                raise ValueError()
                |        __by_stmt_expr_0__ = __by_stmt_expr_1__
                |    else:
            "}
                .replace('|', "")
                .as_str()
            ),
            "got:\n{out}"
        );
    }

    #[test]
    fn coalesce_with_break() {
        let out = check(indoc! {r#"
            def f(items: list[int | None]) -> int:
                total = 0
                for item in items:
                    one = item ?? break
                    total += one
                return total
        "#});
        assert!(
            out.contains(indoc! {"
                def f(items: list[int | None]) -> int:
                    total = 0
                    for item in items:
                        __by_stmt_expr_0__ = item
                        if __by_stmt_expr_0__ is None:
                            break
                        one = __by_stmt_expr_0__
            "}),
            "got:\n{out}"
        );
    }

    #[test]
    fn conditional_expression_with_raise() {
        let out = check(indoc! {"
            def f(x: int) -> int:
                a = x if x > 0 else raise ValueError(x)
                return a
        "});
        assert!(
            out.contains(indoc! {"
                def f(x: int) -> int:
                    if x > 0:
                        __by_stmt_expr_0__ = x
                    else:
                        raise ValueError(x)
                    a = __by_stmt_expr_0__
            "}),
            "got:\n{out}"
        );
    }

    #[test]
    fn boolean_operator_with_return() {
        let out = check(indoc! {"
            def f(x: int) -> int:
                a = x or return 0
                return a
        "});
        assert!(
            out.contains(indoc! {"
                def f(x: int) -> int:
                    __by_stmt_expr_0__ = x
                    if not __by_stmt_expr_0__:
                        return 0
                    a = __by_stmt_expr_0__
            "}),
            "got:\n{out}"
        );
    }

    #[test]
    fn nested_statement_expressions_use_distinct_temporaries() {
        let out = check(indoc! {"
            def f(c: bool, d: bool) -> int:
                a = if c:
                    b = if d:
                        1
                    else:
                        2
                    b
                else:
                    3
                return a
        "});
        assert!(out.contains("__by_stmt_expr_0__"), "got:\n{out}");
        assert!(out.contains("__by_stmt_expr_1__"), "got:\n{out}");
    }

    #[test]
    fn a_lowering_inside_a_branch_still_applies() {
        // the branch bodies pass through as source spans, so lowerings nested in
        // them (here `?.`) compose instead of being copied verbatim
        let out = check(indoc! {"
            class A:
                x: int = 1

            def f(c: bool, a: A?) -> int?:
                v = if c:
                    a?.x
                else:
                    None
                return v
        "});
        assert!(!out.contains("?."), "got:\n{out}");
        assert!(out.contains("__by_stmt_expr_0__ = "), "got:\n{out}");
    }

    #[test]
    fn while_loop_break_value() {
        let out = check(indoc! {"
            def f() -> int:
                a = while True:
                    break 1
                else:
                    0
                return a
        "});
        assert!(
            out.contains(indoc! {"
                def f() -> int:
                    while True:
                        __by_stmt_expr_0__ = 1
                        break
                    else:
                        __by_stmt_expr_0__ = 0
                    a = __by_stmt_expr_0__
            "}),
            "got:\n{out}"
        );
    }

    #[test]
    fn elif_chain() {
        let out = check(indoc! {r#"
            def f(n: int) -> str:
                a = if n == 0:
                    "none"
                elif n == 1:
                    "one"
                else:
                    "many"
                return a
        "#});
        assert!(
            out.contains(indoc! {r#"
                def f(n: int) -> str:
                    if n == 0:
                        __by_stmt_expr_0__ = "none"
                    elif n == 1:
                        __by_stmt_expr_0__ = "one"
                    else:
                        __by_stmt_expr_0__ = "many"
                    a = __by_stmt_expr_0__
            "#}),
            "got:\n{out}"
        );
    }

    /// a loop in tail position supplies its branch's value, breaks included
    #[test]
    fn loop_in_tail_position_of_a_branch() {
        let out = check(indoc! {"
            def f(c: bool, xs: list[int]) -> int:
                a = if c:
                    for x in xs:
                        break x
                    else:
                        -1
                else:
                    0
                return a
        "});
        assert!(
            out.contains(indoc! {"
                def f(c: bool, xs: list[int]) -> int:
                    if c:
                        for x in xs:
                            __by_stmt_expr_0__ = x
                            break
                        else:
                            __by_stmt_expr_0__ = -1
                    else:
                        __by_stmt_expr_0__ = 0
                    a = __by_stmt_expr_0__
            "}),
            "got:\n{out}"
        );
    }

    /// an expression's range excludes its parentheses, so the moved assignment
    /// must not pick up the opening one
    #[test]
    fn parenthesized_tail_stays_balanced() {
        let out = check(indoc! {"
            def f(c: bool) -> int:
                v = (b := 1 if c else raise ValueError())
                return v + b
        "});
        assert!(
            out.contains(indoc! {"
                def f(c: bool) -> int:
                    if c:
                        __by_stmt_expr_0__ = 1
                    else:
                        raise ValueError()
                    b = __by_stmt_expr_0__
                    v = __by_stmt_expr_0__
            "}),
            "got:\n{out}"
        );
    }

    /// nothing reads the value when every branch diverges
    #[test]
    fn every_branch_diverging_reads_nothing() {
        let out = check(indoc! {"
            def f(c: bool) -> int:
                a = if c:
                    raise ValueError()
                else:
                    raise TypeError()
                return a
        "});
        assert!(!out.contains("a = __by_stmt_expr_0__"), "got:\n{out}");
        assert!(out.contains("raise TypeError()"), "got:\n{out}");
    }

    /// a suite continues the line its statement starts on, so the pass refuses
    /// rather than emitting a compound statement after a semicolon
    #[test]
    fn suite_after_a_semicolon_is_refused() {
        let err = transpile(
            indoc! {"
                def f(x: int) -> int:
                    p = 1; q = match x:
                        case _:
                            2
                    return p + q
            "},
            &Config::test_default(),
        );
        assert!(err.is_err(), "expected a transpile error, got: {err:?}");
    }

    /// the moved prefix carries the statement's own lowering with it: a
    /// declaration's keyword is rewritten by an edit on the very range the
    /// prefix occupies, and re-emitting the prefix as text would drop that edit
    /// and leak the keyword into the output
    #[test]
    fn a_declarations_lowering_survives_the_moved_prefix() {
        // a module-level `private` variable is emitted under `_a`, and so is the
        // `print` that reads it
        for (declaration, lowered, read) in [
            ("let a", "a: Final", "a"),
            ("var a", "a", "a"),
            ("let a: int", "a: Final[int]", "a"),
            ("final a: int", "a: Final[int]", "a"),
            ("private a: int", "_a: int", "_a"),
        ] {
            let out = check(&format!(
                "b: int? = None\n{declaration} = b ?? raise ValueError()\nprint(a)\n"
            ));
            assert!(
                out.contains(&format!("{lowered} = __by_stmt_expr_0__\nprint({read})")),
                "`{declaration}`, got:\n{out}"
            );
            assert!(!out.contains(declaration), "`{declaration}`, got:\n{out}");
        }
    }

    /// the suite-bearing form moves the same prefix, so it lowers the same way
    #[test]
    fn a_declaration_takes_a_suite_bearing_value() {
        let out = check(indoc! {"
            let a = match 1:
                case 1:
                    2
                case _:
                    3
            print(a)
        "});
        assert!(
            out.contains(indoc! {"
                match 1:
                    case 1:
                        __by_stmt_expr_0__ = 2
                    case _:
                        __by_stmt_expr_0__ = 3
                a: Final = __by_stmt_expr_0__
            "}),
            "got:\n{out}"
        );
    }

    /// the prefix is re-emitted from source, so the separator before the value —
    /// which may be an unbalanced `(` — is normalised rather than carried along
    #[test]
    fn a_moved_prefix_normalises_its_separator() {
        let parenthesized = check(indoc! {"
            b: int? = None
            let a = (b ?? raise ValueError())
            print(a)
        "});
        assert!(
            parenthesized.contains("a: Final = __by_stmt_expr_0__"),
            "got:\n{parenthesized}"
        );

        let spaced = check(indoc! {"
            b: int? = None
            let a   =   b ?? raise ValueError()
            print(a)
        "});
        assert!(
            spaced.contains("a: Final = __by_stmt_expr_0__"),
            "got:\n{spaced}"
        );
    }

    /// the temporary is written in the function the statement expression stands in, so a
    /// module that binds the same name has its own binding turned into a local of that
    /// function — and the read the branch was written to make raises `UnboundLocalError`
    #[test]
    fn a_temporary_goes_past_a_name_the_module_binds() {
        let out = check(indoc! {"
            __by_stmt_expr_0__ = 7

            def f(x: int) -> int:
                a = if x > 0:
                    __by_stmt_expr_0__
                else:
                    0
                return a
        "});
        assert!(
            out.contains("__by_stmt_expr_0__2 = __by_stmt_expr_0__"),
            "got:\n{out}"
        );
        assert!(out.contains("a = __by_stmt_expr_0__2"), "got:\n{out}");
    }

    #[test]
    fn comments_inside_a_branch_survive() {
        let out = check(indoc! {"
            def f(c: bool) -> int:
                a = if c:
                    # a comment
                    1
                else:
                    2
                return a
        "});
        assert!(out.contains("# a comment"), "got:\n{out}");
    }

    #[test]
    fn an_anonymous_def_takes_the_temporary_as_its_name() {
        let out = check(indoc! {r#"
            let a = def (x: int) -> int:
                print("hi")
                return x
            print(a(1))
        "#});
        assert!(
            out.contains(indoc! {r#"
                def __by_stmt_expr_0__(x: int) -> int:
                    print("hi")
                    return x
                a: Final = __by_stmt_expr_0__
            "#}),
            "got:\n{out}"
        );
    }

    #[test]
    fn a_temporary_in_a_class_body_is_deleted() {
        let out = check(indoc! {"
            class C:
                a = def (self) -> int:
                    return 1
                b = if True:
                    1
                else:
                    2
        "});
        assert!(
            out.contains(indoc! {"
                class C:
                    def __by_stmt_expr_0__(self) -> int:
                        return 1
                    a = __by_stmt_expr_0__
                    del __by_stmt_expr_0__
                    if True:
                        __by_stmt_expr_1__ = 1
                    else:
                        __by_stmt_expr_1__ = 2
                    b: int = __by_stmt_expr_1__
                    del __by_stmt_expr_1__
            "}),
            "got:\n{out}"
        );
    }

    #[test]
    fn a_reified_anonymous_def_is_decorated_where_it_is_defined() {
        let source = indoc! {"
            let f = def [T]() -> None:
                print(T)
        "};
        let below_312 = transpile(
            source,
            &Config {
                min_version: PythonVersion::PY311,
                ..Config::test_default()
            },
        )
        .unwrap_err();
        assert!(
            below_312.contains("an anonymous `def` has reified type parameters"),
            "{below_312}"
        );
        let out = transpile(
            source,
            &Config {
                min_version: PythonVersion::PY312,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            out.contains(indoc! {"
                @generic  # basedpython: reified
                def __by_stmt_expr_0__[T]() -> None:
                    print(T)
                f: Final = __by_stmt_expr_0__
            "}),
            "got:\n{out}"
        );
    }

    #[test]
    fn a_returned_anonymous_def_is_a_closure() {
        let out = check(indoc! {"
            def make_adder(n: int) -> (int) -> int:
                return def (x: int) -> int:
                    return x + n
        "});
        assert!(
            out.contains(indoc! {"
                def make_adder(n: int) -> Callable[[int], int]:
                    def __by_stmt_expr_0__(x: int) -> int:
                        return x + n
                    return __by_stmt_expr_0__
            "}),
            "got:\n{out}"
        );
    }

    #[test]
    fn an_anonymous_def_keeps_what_its_header_says() {
        let out = check(indoc! {"
            let ident = def [T](x: T) -> T:
                return x
            let short = def (x: int) -> int: return x * 2
            let wait = async def () -> None:
                pass
        "});
        for expected in [
            "def __by_stmt_expr_0__(x: _T) -> _T:\n    return x\nident: Final = __by_stmt_expr_0__",
            "def __by_stmt_expr_1__(x: int) -> int: return x * 2\nshort: Final = __by_stmt_expr_1__",
            "async def __by_stmt_expr_2__() -> None:\n    pass\nwait: Final = __by_stmt_expr_2__",
        ] {
            assert!(out.contains(expected), "expected {expected:?}, got:\n{out}");
        }
    }

    #[test]
    fn a_lowering_inside_an_anonymous_def_still_applies() {
        let out = check(indoc! {"
            let h = def (x: int?) -> int raises ValueError:
                return x ?? 0
        "});
        assert!(
            out.contains(indoc! {"
                def __by_stmt_expr_0__(x: int | None) -> int:
                    return x if x is not None else 0
                h: Final = __by_stmt_expr_0__
            "}),
            "got:\n{out}"
        );
    }

    /// an anonymous `def` that is the value of a branch defines the function under the
    /// temporary of the statement expression, rather than assigning a second temporary to it
    #[test]
    fn an_anonymous_def_as_a_branch_value_is_defined_under_the_temporary() {
        let out = check(indoc! {"
            def pick(k: int) -> (int) -> int:
                let f = match k:
                    case 1:
                        def (x: int) -> int:
                            return x + 1
                    case _:
                        def (x: int) -> int:
                            return x
                return f
        "});
        assert!(
            out.contains(indoc! {"
                def pick(k: int) -> Callable[[int], int]:
                    match k:
                        case 1:
                            def __by_stmt_expr_0__(x: int) -> int:
                                return x + 1
                        case _:
                            def __by_stmt_expr_0__(x: int) -> int:
                                return x
                    f: Final = __by_stmt_expr_0__
            "}),
            "got:\n{out}"
        );
    }
}
