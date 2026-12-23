use ruff_formatter::write;
use ruff_python_ast::AnyNodeRef;
use ruff_python_ast::helpers::is_top_star_marker;
use ruff_python_ast::{Expr, ExprStarred};

use crate::comments::dangling_comments;

use crate::expression::parentheses::{NeedsParentheses, OptionalParentheses};
use crate::prelude::*;

#[derive(Default)]
pub struct FormatExprStarred;

impl FormatNodeRule<ExprStarred> for FormatExprStarred {
    fn fmt_fields(&self, item: &ExprStarred, f: &mut PyFormatter) -> FormatResult<()> {
        let ExprStarred {
            range: _,
            node_index: _,
            value,
            is_annotated,
            ctx: _,
        } = item;

        let comments = f.context().comments().clone();
        let dangling = comments.dangling(item);

        // basedpython: a variadic subscript argument, `A[*=int]` or `A[**=int]`. the other places
        // an annotated star is written, a parameter list and a typed dict literal, spell it with
        // a `:` and format it themselves
        if *is_annotated {
            return match value.as_ref() {
                Expr::Starred(inner) if !is_top_star_marker(value) => write!(
                    f,
                    [
                        token("**="),
                        dangling_comments(dangling),
                        inner.value.format()
                    ]
                ),
                value => write!(
                    f,
                    [token("*="), dangling_comments(dangling), value.format()]
                ),
            };
        }

        write!(f, [token("*"), dangling_comments(dangling), value.format()])
    }
}

impl NeedsParentheses for ExprStarred {
    fn needs_parentheses(
        &self,
        _parent: AnyNodeRef,
        _context: &PyFormatContext,
    ) -> OptionalParentheses {
        OptionalParentheses::Multiline
    }
}
