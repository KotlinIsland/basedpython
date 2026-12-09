use ruff_python_ast::{AnyNodeRef, ExprStatement};

use crate::expression::parentheses::{NeedsParentheses, OptionalParentheses};
use crate::prelude::*;

#[derive(Default)]
pub struct FormatExprStatement;

impl FormatNodeRule<ExprStatement> for FormatExprStatement {
    fn fmt_fields(&self, item: &ExprStatement, f: &mut PyFormatter) -> FormatResult<()> {
        item.stmt.format().fmt(f)
    }
}

impl NeedsParentheses for ExprStatement {
    fn needs_parentheses(
        &self,
        _parent: AnyNodeRef,
        _context: &PyFormatContext,
    ) -> OptionalParentheses {
        // a suite cannot be wrapped in parentheses
        OptionalParentheses::Never
    }
}
