use ruff_formatter::write;
use ruff_python_ast::ExprPredicateElse;

use crate::prelude::*;

/// basedpython `place is T else place is not U`, the narrowing a return annotation spells
/// for each outcome of the call.
///
/// The predicate as a whole cannot be parenthesized: `-> (x is int else False)` reads the
/// `else` as part of a conditional expression missing its `if`. So it is never split at the
/// `else`, and a long one breaks inside the brackets of the types it names instead.
#[derive(Default)]
pub struct FormatExprPredicateElse;

impl FormatNodeRule<ExprPredicateElse> for FormatExprPredicateElse {
    fn fmt_fields(&self, item: &ExprPredicateElse, f: &mut PyFormatter) -> FormatResult<()> {
        let ExprPredicateElse {
            range: _,
            node_index: _,
            when_true,
            when_false,
        } = item;
        write!(
            f,
            [
                when_true.format(),
                space(),
                token("else"),
                space(),
                when_false.format()
            ]
        )
    }
}
