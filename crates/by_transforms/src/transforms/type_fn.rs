//! AST pass that erases `type def` declarations.
//!
//! ```by
//! type def F[X]:
//!     if X <= int:
//!         return int
//!     return str
//!
//! def f(a: F[bool]): ...
//! ```
//!
//! lowers to
//!
//! ```python
//! def f(a: int): ...
//! ```
//!
//! the *applications* are rewritten by the symbolic fold pass, which reads back
//! the type ty resolved each `F[...]` to (see
//! [`TypeInfo::is_type_fn_application`]). this pass removes what is left: the
//! declaration itself, which has no runtime meaning once every application has
//! been inlined.
//!
//! [`TypeInfo::is_type_fn_application`]: crate::type_info::TypeInfo::is_type_fn_application

use std::borrow::Cow;

use ruff_python_ast::helpers::is_type_def;
use ruff_python_ast::visitor::transformer::{self, Transformer};
use ruff_python_ast::visitor::{Visitor, walk_stmt};
use ruff_python_ast::{AtomicNodeIndex, Expr, ModModule, Stmt, StmtFunctionDef, StmtPass, Suite};
use ruff_text_size::{Ranged, TextRange, TextSize};

use super::ast_driver::{AstPass, PassContext};

pub(crate) struct TypeFnPass<'a> {
    source: &'a str,
}

impl<'a> TypeFnPass<'a> {
    pub(crate) fn new(source: &'a str) -> Self {
        Self { source }
    }
}

impl AstPass for TypeFnPass<'_> {
    fn run(&self, module: &mut ModModule, ctx: &mut PassContext) {
        let mut erased = Erased {
            source: self.source,
            edits: Vec::new(),
        };
        erased.visit_body(&module.body);
        ctx.text_edits.extend(erased.edits);
    }
}

/// the edits that erase each `type def`, in whatever block it is declared
struct Erased<'a> {
    source: &'a str,
    edits: Vec<(TextRange, String)>,
}

impl<'a> Visitor<'a> for Erased<'_> {
    fn visit_body(&mut self, body: &'a [Stmt]) {
        // erasing every member of a class body would leave `class A:` with nothing
        // under it, which does not parse — the first erasure keeps the block alive by
        // leaving a `pass` behind instead of deleting outright
        let mut keep_block_alive = body_would_be_emptied(body);

        for stmt in body {
            let Stmt::FunctionDef(function) = stmt else {
                self.visit_stmt(stmt);
                continue;
            };
            if !is_type_def(function) {
                self.visit_stmt(stmt);
                continue;
            }
            let range = erased_range(function, self.source);
            let replacement = if keep_block_alive {
                keep_block_alive = false;
                let indent = usize::from(function.range().start() - range.start());
                format!("{}pass\n", " ".repeat(indent))
            } else {
                String::new()
            };
            self.edits.push((range, replacement));
        }
    }

    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        walk_stmt(self, stmt);
    }

    // no expression has a block in it
    fn visit_expr(&mut self, _: &'a Expr) {}
}

/// `suite` with nothing in its `type def`s, which python is not given.
pub(crate) fn suite_without_type_functions(suite: &Suite) -> Cow<'_, Suite> {
    struct Finder(bool);

    impl<'a> Visitor<'a> for Finder {
        fn visit_stmt(&mut self, stmt: &'a Stmt) {
            self.0 = self.0 || matches!(stmt, Stmt::FunctionDef(function) if is_type_def(function));
            if !self.0 {
                walk_stmt(self, stmt);
            }
        }

        fn visit_expr(&mut self, _: &'a Expr) {}
    }

    let mut finder = Finder(false);
    finder.visit_body(suite);
    if !finder.0 {
        return Cow::Borrowed(suite);
    }
    let mut suite = suite.clone();
    empty_type_functions(&mut suite);
    Cow::Owned(suite)
}

/// Leaves of each `type def` in `body` a function that does nothing, which is what says where it is.
pub(crate) fn empty_type_functions(body: &mut [Stmt]) {
    struct Emptier;

    impl Transformer for Emptier {
        fn visit_stmt(&self, stmt: &mut Stmt) {
            match stmt {
                Stmt::FunctionDef(function) if is_type_def(function) => {
                    function.type_params = None;
                    function.returns = None;
                    // a `def` with no body at all is a declaration that other passes complete
                    let range = function
                        .body
                        .first()
                        .map_or_else(|| TextRange::empty(function.end()), Ranged::range);
                    function.body = vec![Stmt::Pass(StmtPass {
                        node_index: AtomicNodeIndex::NONE,
                        range,
                    })]
                    .into();
                }
                _ => transformer::walk_stmt(self, stmt),
            }
        }

        fn visit_expr(&self, _: &mut Expr) {}
    }

    Emptier.visit_body(body);
}

/// Whether erasing this body's `type def`s would leave it with no statements.
fn body_would_be_emptied(body: &[Stmt]) -> bool {
    !body.is_empty()
        && body
            .iter()
            .all(|stmt| matches!(stmt, Stmt::FunctionDef(f) if is_type_def(f)))
}

/// The range to delete: the statement and the newline that terminates it, plus any
/// *following* blank lines — but only as far as the next line that is indented at
/// least as deeply as the declaration itself.
///
/// The bound matters. A `type def` at the end of a class body is followed by a
/// blank line and then a dedented, module-level statement; swallowing that blank
/// line splices the dedented statement onto the end of the class block, silently
/// turning a module-level function into a method.
fn erased_range(function: &StmtFunctionDef, source: &str) -> TextRange {
    let statement_start = usize::from(function.range().start());
    // delete from the *line* start: the declaration's own indentation is not part
    // of its node range, and leaving it behind would prepend it to whatever line
    // follows — over-indenting the next member of the same block
    let line_start = source[..statement_start]
        .rfind('\n')
        .map_or(0, |newline| newline + 1);
    let indent = statement_start - line_start;

    let mut end = usize::from(function.range().end());
    // the statement's own line terminator always goes
    match source[end..].find('\n') {
        Some(newline) => end += newline + 1,
        None => end = source.len(),
    }

    // then blank lines, but only while what follows stays inside this block
    while let Some(newline) = source[end..].find('\n') {
        let rest = &source[end..];
        if !rest[..newline].trim().is_empty() {
            break;
        }
        let after_blank = &rest[newline + 1..];
        let next_indent = after_blank.len() - after_blank.trim_start_matches([' ', '\t']).len();
        if !after_blank.trim_start().is_empty() && next_indent < indent {
            break;
        }
        end += newline + 1;
    }

    TextRange::new(
        TextSize::try_from(line_start).unwrap_or(function.range().start()),
        TextSize::try_from(end).unwrap_or(function.range().end()),
    )
}

#[cfg(test)]
mod tests {
    use crate::{Config, transpile};
    use indoc::indoc;

    fn check(input: &str, expected: &str) {
        assert_eq!(
            transpile(input, &Config::test_default()).unwrap(),
            crate::python_passthrough::lazify_expected(expected)
        );
    }

    #[test]
    fn application_is_inlined_and_declaration_erased() {
        check(
            indoc! {"
                type def F[X]:
                    if X <= int:
                        return int
                    return str

                def f(a: F[bool], b: F[str]) -> F[bool]:
                    return a
            "},
            indoc! {"
                def f(a: int, b: str) -> int:
                    return a
            "},
        );
    }

    #[test]
    fn erasing_a_class_member_keeps_following_statements_at_module_level() {
        check(
            indoc! {"
                class A:
                    type def F[X]:
                        return int

                def f(a: A.F[bool]) -> None: ...
            "},
            indoc! {"
                class A:
                    pass

                def f(a: int) -> None: ...
            "},
        );
    }

    #[test]
    fn module_of_nothing_but_type_functions() {
        check(
            indoc! {"
                type def F[X]:
                    return int

                type def G[X]:
                    return str
            "},
            "pass\n",
        );
        check("type def F[X]:\n    return int", "pass\n");
    }

    #[test]
    fn declaration_in_a_nested_block_is_erased() {
        check(
            indoc! {"
                import sys

                if sys.platform == \"win32\":
                    type def F[X]:
                        return int
                else:
                    type def F[X]:
                        return int

                def f():
                    type def G[X: literal str]:
                        return X?
                    let a: G[\"a\"] = None
                    return a
            "},
            indoc! {"
                from typing import Final, Literal
                import sys

                if sys.platform == \"win32\":
                    pass
                else:
                    pass

                def f():
                    a: Final[Literal[\"a\"] | None] = None
                    return a
            "},
        );
    }

    #[test]
    fn anonymous_forms_in_a_body() {
        check(
            indoc! {"
                type def Row[X]:
                    return (id: int, value: X)

                type def Handler[*Xs]:
                    return (*Xs, flag: bool) -> None

                def f(a: Row[str]):
                    return a.value
            "},
            indoc! {"
                from typing import Any
                def f(a: Any):
                    return a.value
            "},
        );
    }

    #[test]
    fn intersection_result_is_written_for_python() {
        check(
            indoc! {"
                class A: ...

                type def Both[X]:
                    return X & A

                type def Without[X]:
                    return ~X

                def f(a: Both[list[int]], b: Without[int]): ...
            "},
            indoc! {"
                from ty_extensions import Intersection, Not
                class A: ...

                def f(a: Intersection[list[int], A], b: Not[int]): ...
            "},
        );
    }

    #[test]
    fn erasing_one_of_several_class_members_leaves_no_pass() {
        check(
            indoc! {"
                class A:
                    type def F[X]:
                        return int

                    def m(self) -> None: ...
            "},
            indoc! {"
                class A:
                    def m(self) -> None: ...
            "},
        );
    }

    #[test]
    fn body_in_basedpython_is_lowered_before_it_runs() {
        check(
            indoc! {"
                type def Entry[X]:
                    let kind = str
                    return (kind, X?)

                def f(a: Entry[int]): ...
            "},
            indoc! {"
                def f(a: tuple[str, int | None]): ...
            "},
        );
    }

    #[test]
    fn nothing_a_declaration_holds_reaches_the_output() {
        check(
            indoc! {"
                class A:
                    type def F[X: literal str = \"a\"] -> int?:
                        let y = X?
                        return int

                    a: int = 1
            "},
            indoc! {"
                class A:
                    a: int = 1
            "},
        );
    }

    #[test]
    fn subscript_in_a_body_is_evaluated() {
        check(
            indoc! {"
                type def Column[X]:
                    let kinds = {\"integer\": int}
                    return dict[str, kinds[X.literal]]

                def f(a: Column[\"integer\"]): ...
            "},
            indoc! {"
                def f(a: dict[str, int]): ...
            "},
        );
    }

    #[test]
    fn union_result_is_inlined() {
        check(
            indoc! {"
                type def Opt[X]:
                    return X | None

                def f(a: Opt[int]):
                    print(a)
            "},
            indoc! {"
                def f(a: int | None):
                    print(a)
            "},
        );
    }
}
