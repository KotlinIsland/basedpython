use ruff_formatter::{format_args, write};
use ruff_python_ast::AnyNodeRef;
use ruff_python_ast::ExprNamed;

use crate::comments::dangling_comments;
use crate::expression::parentheses::{
    NeedsParentheses, OptionalParentheses, in_parentheses_only_soft_line_break_or_space,
};
use crate::prelude::*;

#[derive(Default)]
pub struct FormatExprNamed;

impl FormatNodeRule<ExprNamed> for FormatExprNamed {
    fn fmt_fields(&self, item: &ExprNamed, f: &mut PyFormatter) -> FormatResult<()> {
        let ExprNamed {
            target,
            value,
            // an inline protocol is formatted verbatim, so its members never reach here
            is_let: _,
            range: _,
            node_index: _,
        } = item;

        // This context, a dangling comment is a comment between the `:=` and the value.
        let comments = f.context().comments().clone();
        let dangling = comments.dangling(item);

        // basedpython: a keyword subscript argument — `A[foo=int]`. the field
        // shares the `Named` encoding with the walrus, so printing the `:=`
        // form here would turn a keyword field into an assignment. a label
        // never breaks from its `=`, matching a call's keyword arguments
        if let Some(label) = item.label() {
            write!(f, [label.format(), token("=")])?;

            if !dangling.is_empty() {
                write!(f, [dangling_comments(dangling), hard_line_break()])?;
            }

            return write!(f, [value.format()]);
        }

        // basedpython: a variadic subscript argument whose type is itself unpacked, `A[*=*Ts]`
        if target.is_starred_expr() {
            write!(f, [token("*=")])?;

            if !dangling.is_empty() {
                write!(f, [dangling_comments(dangling), hard_line_break()])?;
            }

            return write!(f, [value.format()]);
        }

        write!(
            f,
            [
                group(&format_args![
                    target.format(),
                    in_parentheses_only_soft_line_break_or_space()
                ]),
                token(":=")
            ]
        )?;

        if dangling.is_empty() {
            write!(f, [space()])?;
        } else {
            write!(f, [dangling_comments(dangling), hard_line_break()])?;
        }

        write!(f, [value.format()])
    }
}

impl NeedsParentheses for ExprNamed {
    fn needs_parentheses(
        &self,
        parent: AnyNodeRef,
        _context: &PyFormatContext,
    ) -> OptionalParentheses {
        // basedpython: a keyword subscript argument can never be parenthesized —
        // `A[(foo=int)]` parses as an anonymous named tuple value, not a field
        // of the subscript
        if self.label().is_some() || self.target.is_starred_expr() {
            return OptionalParentheses::Never;
        }

        // Unlike tuples, named expression parentheses are not part of the range even when
        // mandatory. See [PEP 572](https://peps.python.org/pep-0572/) for details.
        if parent.is_stmt_ann_assign()
            || parent.is_stmt_assign()
            || parent.is_stmt_aug_assign()
            || parent.is_stmt_assert()
            || parent.is_stmt_return()
            || parent.is_except_handler_except_handler()
            || parent.is_with_item()
            || parent.is_expr_yield()
            || parent.is_expr_yield_from()
            || parent.is_expr_await()
            || parent.is_stmt_delete()
            || parent.is_stmt_for()
            || parent.is_stmt_function_def()
            || parent.is_expr_lambda()
        {
            OptionalParentheses::Always
        } else {
            OptionalParentheses::Multiline
        }
    }
}
