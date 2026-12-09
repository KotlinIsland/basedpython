use ruff_formatter::write;
use ruff_python_ast::StmtBreak;

use crate::prelude::*;
use crate::statement::stmt_assign::FormatStatementsLastExpression;

#[derive(Default)]
pub struct FormatStmtBreak;

impl FormatNodeRule<StmtBreak> for FormatStmtBreak {
    fn fmt_fields(&self, item: &StmtBreak, f: &mut PyFormatter) -> FormatResult<()> {
        let StmtBreak {
            range: _,
            node_index: _,
            value,
        } = item;

        token("break").fmt(f)?;

        match value.as_deref() {
            Some(value) => write!(
                f,
                [
                    space(),
                    FormatStatementsLastExpression::left_to_right(value, item)
                ]
            ),
            None => Ok(()),
        }
    }
}
