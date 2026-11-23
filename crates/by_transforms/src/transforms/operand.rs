//! an expression copied out of the source into text a lowering writes around it

use ruff_python_ast::token::{TokenKind, Tokens};
use ruff_python_ast::{OperatorPrecedence, PySourceType, Stmt};
use ruff_text_size::{Ranged, TextRange, TextSize};

/// an expression a template passes through, with where the text around it puts it
///
/// an expression's range stops inside the parentheses the source grouped it with, so copied
/// beside an operator it may be read as another expression: `(x or y) is T` written as
/// `x or y is None`. whether it needs parentheses there is decided by what it is written as,
/// which a lowering of its own may have made something else (`a ?? b` is a conditional
/// expression), and not by what the source had
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Operand {
    span: TextRange,
    place: Place,
    /// whether the text around it leaves a line break in it to end the statement
    unbracketed: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    /// where an expression that binds less tightly than this is read as another
    Binding(OperatorPrecedence),
    /// after the `=` of an assignment
    Assigned,
}

impl Operand {
    /// an operand of a comparison
    pub(crate) fn compared(expr: &impl Ranged) -> Self {
        Self::new(expr, Place::Binding(OperatorPrecedence::BitOr))
    }

    /// one of the arguments of a call, or the elements of a display
    pub(crate) fn element(expr: &impl Ranged) -> Self {
        Self::new(expr, Place::Binding(OperatorPrecedence::Assign))
    }

    /// a value named where it is written: what a `:=`, a keyword argument or a dictionary key
    /// stands for, or the last operand of a conditional expression
    pub(crate) fn value(expr: &impl Ranged) -> Self {
        Self::new(expr, Place::Binding(OperatorPrecedence::Lambda))
    }

    /// the value of an assignment, which ends where its line does
    pub(crate) fn assigned(expr: &impl Ranged) -> Self {
        Self::new(expr, Place::Assigned).unbracketed()
    }

    /// what the header of an `if`, a `match` or a `case` reads, which ends where its line does
    pub(crate) fn header(expr: &impl Ranged) -> Self {
        Self::element(expr).unbracketed()
    }

    fn new(expr: &impl Ranged, place: Place) -> Self {
        Self {
            span: expr.range(),
            place,
            unbracketed: false,
        }
    }

    /// the operand where the text around it brackets nothing
    pub(crate) fn unbracketed(self) -> Self {
        Self {
            unbracketed: true,
            ..self
        }
    }

    pub(crate) fn span(&self) -> TextRange {
        self.span
    }

    /// whether `text`, what the operand is written as, has to be parenthesized here. `None`
    /// when it is not an expression
    pub(crate) fn needs_parentheses(&self, text: &str) -> Option<bool> {
        // in parentheses, where a line break ends nothing. the last one is on a line of its
        // own, clear of a comment
        let bracketed = format!("({text}\n)");
        let parsed = ruff_python_parser::parse_unchecked_source(&bracketed, PySourceType::Python);
        let [Stmt::Expr(statement)] = &**parsed.suite() else {
            return None;
        };
        if !parsed.has_valid_syntax() {
            return None;
        }
        let written = &*statement.value;
        let opening = TextSize::of('(');
        let closing = TextSize::of(bracketed.as_str()) - TextSize::of("\n)");
        let breaks = breaks_line(parsed.tokens(), closing)?;
        // a tuple or a generator takes the parentheses written here for its own
        let bare = written.start() < opening;
        if !bare
            && parsed.tokens().iter().any(|token| {
                token.kind() == TokenKind::Lpar
                    && token.start() >= opening
                    && token.end() <= written.start()
            })
        {
            return Some(false);
        }
        if self.unbracketed && breaks {
            return Some(true);
        }
        Some(match self.place {
            // a tuple needs no parentheses where nothing else is written on the line
            _ if bare => !(self.unbracketed && written.is_tuple_expr()),
            Place::Binding(least) => OperatorPrecedence::from_expr(written) < least,
            Place::Assigned => written.is_named_expr(),
        })
    }
}

/// whether `tokens`, which are in parentheses, break a line outside any brackets of their own
/// ahead of `end`. `None` when those parentheses are closed there
fn breaks_line(tokens: &Tokens, end: TextSize) -> Option<bool> {
    let mut depth = 0usize;
    let mut breaks = false;
    for token in tokens.iter().take_while(|token| token.start() < end) {
        match token.kind() {
            TokenKind::Lpar | TokenKind::Lsqb | TokenKind::Lbrace => depth += 1,
            TokenKind::Rpar | TokenKind::Rsqb | TokenKind::Rbrace => {
                depth = depth.checked_sub(1).filter(|depth| *depth > 0)?;
            }
            TokenKind::NonLogicalNewline => breaks |= depth == 1,
            _ => {}
        }
    }
    Some(breaks)
}

#[cfg(test)]
mod tests {
    use super::Operand;
    use ruff_text_size::{TextRange, TextSize};

    /// whether `text` is parenthesized as an operand of a comparison, as an element and as a
    /// value
    #[track_caller]
    fn parenthesized(text: &str, expected: [bool; 3]) {
        let range = TextRange::up_to(TextSize::of(text));
        let places = [
            Operand::compared(&range),
            Operand::element(&range),
            Operand::value(&range),
        ];
        assert_eq!(
            places.map(|place| place.needs_parentheses(text)),
            expected.map(Some),
            "{text}"
        );
    }

    #[test]
    fn what_binds_less_tightly_is_parenthesized() {
        parenthesized("yield x", [true, true, true]);
        parenthesized("yield from x", [true, true, true]);
        parenthesized("v := x", [true, false, true]);
        parenthesized("lambda: x", [true, false, false]);
        parenthesized("x if c else y", [true, false, false]);
        parenthesized("x or y", [true, false, false]);
        parenthesized("x and y", [true, false, false]);
        parenthesized("not x", [true, false, false]);
        parenthesized("x < y", [true, false, false]);
        parenthesized("x | y", [false, false, false]);
        parenthesized("x ** y", [false, false, false]);
        parenthesized("await x", [false, false, false]);
        parenthesized("x.y", [false, false, false]);
        parenthesized("x", [false, false, false]);
    }

    /// the parentheses written around an operand would become a tuple's or a generator's own
    #[test]
    fn a_tuple_or_a_generator_without_parentheses_is_parenthesized() {
        parenthesized("x, y", [true, true, true]);
        parenthesized("i for i in x", [true, true, true]);
        parenthesized("(x, y)", [false, false, false]);
        parenthesized("(i for i in x)", [false, false, false]);
    }

    #[test]
    fn parentheses_already_written_are_enough() {
        parenthesized("(x or y)", [false, false, false]);
        parenthesized("((v := x))", [false, false, false]);
        parenthesized("(x) or (y)", [true, false, false]);
        parenthesized("(x or y) + (z)", [false, false, false]);
    }

    /// how a lowering's own text is read, whatever it was written for
    #[test]
    fn several_lines_are_read_as_one_expression() {
        parenthesized("x  # why\n    or y", [true, false, false]);
        parenthesized("x\n    .y", [false, false, false]);
    }

    /// a line break ends a statement unless something brackets it
    #[test]
    fn a_line_break_is_parenthesized_where_nothing_brackets_it() {
        for (text, expected) in [
            ("x\n    .y", true),
            ("x(\n    y\n)", false),
            ("x", false),
            ("\"\"\"x\n\"\"\"", false),
            ("(\n    x\n)", false),
        ] {
            let range = TextRange::up_to(TextSize::of(text));
            assert_eq!(
                Operand::value(&range).unbracketed().needs_parentheses(text),
                Some(expected),
                "{text}"
            );
        }
    }

    /// python takes a tuple and a `yield` bare after an `=`, and a tuple in a header
    #[test]
    fn a_statement_takes_what_an_operator_does_not() {
        for (text, assigned, header) in [
            ("yield x", false, true),
            ("v := x", true, false),
            ("x, y", false, false),
            ("x or y", false, false),
            ("x,\n    y", true, true),
        ] {
            let range = TextRange::up_to(TextSize::of(text));
            assert_eq!(
                Operand::assigned(&range).needs_parentheses(text),
                Some(assigned),
                "{text}"
            );
            assert_eq!(
                Operand::header(&range).needs_parentheses(text),
                Some(header),
                "{text}"
            );
        }
    }

    #[test]
    fn text_that_is_no_expression_is_not_one() {
        let range = TextRange::up_to(TextSize::of("x("));
        assert_eq!(Operand::element(&range).needs_parentheses("x("), None);
        assert_eq!(Operand::element(&range).needs_parentheses("x) + (y"), None);
    }
}
