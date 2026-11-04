//! basedpython: a string the transpiler writes into a replacement field of an f-string the
//! python keeps, and how it is spelled there
//!
//! before python 3.12 a replacement field can hold neither a backslash nor the quote of an
//! f-string it sits in (pep 701 lifted both). a lowering that writes a string of its own there,
//! such as the `Literal[...]` a template literal type is written as, spells it with
//! [`str_literal_in_fields`], and the checker refuses a string no spelling can hold by the same
//! function, so `by check` never passes a program the transpiler then refuses

use std::fmt;

use ruff_python_ast::str::Quote;
use ruff_python_ast::visitor::source_order::{SourceOrderVisitor, walk_f_string};
use ruff_python_ast::{FString, InterpolatedStringElement, PythonVersion, Stmt, StringFlags};
use ruff_text_size::{Ranged, TextRange};

use crate::python_str_literal;

/// every replacement field of every f-string in a module, with the quote of the f-string it
/// belongs to
#[derive(Debug, Default)]
pub struct FStringFields {
    fields: Vec<(TextRange, Quote)>,
}

impl FStringFields {
    pub fn collect(body: &[Stmt]) -> Self {
        let mut fields = FStringFields::default();
        fields.visit_body(body);
        fields
    }

    /// the quotes of the f-strings `range` sits in a replacement field of
    pub fn quotes_around(&self, range: TextRange) -> Vec<Quote> {
        let mut quotes = Vec::new();
        for (field, quote) in &self.fields {
            if field.contains_range(range) && !quotes.contains(quote) {
                quotes.push(*quote);
            }
        }
        quotes
    }
}

impl<'a> SourceOrderVisitor<'a> for FStringFields {
    fn visit_f_string(&mut self, f_string: &'a FString) {
        let quote = f_string.flags.quote_style();
        for element in &f_string.elements {
            if let InterpolatedStringElement::Interpolation(field) = element {
                self.fields.push((field.range(), quote));
            }
        }
        walk_f_string(self, f_string);
    }
}

/// why a string has no spelling in the replacement fields it is written in
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnwritableString {
    /// it holds a character only a backslash escape writes
    Escape(char),
    /// the f-strings around it use both quotes, so none is left to delimit it with
    NoQuote,
    /// it holds the quote of an f-string around it
    EnclosingQuote(Quote),
    /// it holds the one quote left to delimit it with
    OwnQuote(Quote),
}

impl fmt::Display for UnwritableString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UnwritableString::Escape(character) => write!(
                f,
                "it holds `{}`, which only a backslash escape writes",
                character.escape_debug()
            ),
            UnwritableString::NoQuote => f.write_str(
                "the f-strings around it use both quote characters, leaving none to delimit it",
            ),
            UnwritableString::EnclosingQuote(quote) => write!(
                f,
                "it holds `{}`, the quote of an f-string around it",
                quote.as_char()
            ),
            UnwritableString::OwnQuote(quote) => write!(
                f,
                "it holds `{}`, the only quote left to delimit it with",
                quote.as_char()
            ),
        }
    }
}

/// `value` as a python string literal, for a replacement field of f-strings quoted with each of
/// `around` in a python of version `target`, preferring double quotes
///
/// before 3.12 the literal takes a quote none of `around` uses and holds neither a quote of
/// theirs, nor its own, nor anything a backslash escapes. a triple-quoted f-string's quote is
/// taken as wholly as a single-quoted one's
pub fn str_literal_in_fields(
    value: &str,
    around: &[Quote],
    target: PythonVersion,
) -> Result<String, UnwritableString> {
    if around.is_empty() || target >= PythonVersion::PY312 {
        return Ok(python_str_literal(value));
    }
    let quote = [Quote::Double, Quote::Single]
        .into_iter()
        .find(|quote| !around.contains(quote))
        .ok_or(UnwritableString::NoQuote)?;
    for character in value.chars() {
        if character == '\\' || character.is_control() {
            return Err(UnwritableString::Escape(character));
        }
        if let Some(held) = [Quote::Double, Quote::Single]
            .into_iter()
            .find(|held| held.as_char() == character)
        {
            if around.contains(&held) {
                return Err(UnwritableString::EnclosingQuote(held));
            }
            if held == quote {
                return Err(UnwritableString::OwnQuote(held));
            }
        }
    }
    Ok(format!("{0}{value}{0}", quote.as_char()))
}

#[cfg(test)]
mod tests {
    use ruff_python_ast::PythonVersion;
    use ruff_python_ast::str::Quote;

    use super::{UnwritableString, str_literal_in_fields};

    const PY311: PythonVersion = PythonVersion::PY311;

    #[test]
    fn outside_an_f_string_any_string_is_written() {
        assert_eq!(
            str_literal_in_fields("a\"b\n", &[], PY311).as_deref(),
            Ok("\"a\\\"b\\n\"")
        );
    }

    #[test]
    fn from_312_a_field_takes_any_string() {
        assert_eq!(
            str_literal_in_fields("a\"b", &[Quote::Double], PythonVersion::PY312).as_deref(),
            Ok("\"a\\\"b\"")
        );
    }

    #[test]
    fn a_field_takes_the_quote_its_f_string_does_not_use() {
        assert_eq!(
            str_literal_in_fields("ab", &[Quote::Double], PY311).as_deref(),
            Ok("'ab'")
        );
        assert_eq!(
            str_literal_in_fields("ab", &[Quote::Single], PY311).as_deref(),
            Ok("\"ab\"")
        );
    }

    #[test]
    fn a_field_refuses_what_its_quote_cannot_hold() {
        assert_eq!(
            str_literal_in_fields("a\"b", &[Quote::Double], PY311),
            Err(UnwritableString::EnclosingQuote(Quote::Double))
        );
        assert_eq!(
            str_literal_in_fields("it's", &[Quote::Double], PY311),
            Err(UnwritableString::OwnQuote(Quote::Single))
        );
        assert_eq!(
            str_literal_in_fields("a\\b", &[Quote::Single], PY311),
            Err(UnwritableString::Escape('\\'))
        );
        assert_eq!(
            str_literal_in_fields("a\nb", &[Quote::Single], PY311),
            Err(UnwritableString::Escape('\n'))
        );
        assert_eq!(
            str_literal_in_fields("ab", &[Quote::Single, Quote::Double], PY311),
            Err(UnwritableString::NoQuote)
        );
    }
}
