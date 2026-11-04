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
use ruff_python_ast::visitor::source_order::{SourceOrderVisitor, walk_expr, walk_f_string};
use ruff_python_ast::{Expr, FString, InterpolatedStringElement, PythonVersion, Stmt, StringFlags};
use ruff_python_parser::parse_expression;
use ruff_text_size::{Ranged, TextRange};

use crate::python_str_literal;

/// every replacement field of every f-string in a module, with the quote of the f-string it
/// belongs to, and the python the module is written for
#[derive(Debug, Default)]
pub struct FStringFields {
    fields: Vec<(TextRange, Quote)>,
    target: PythonVersion,
}

impl FStringFields {
    pub fn collect(body: &[Stmt], target: PythonVersion) -> Self {
        let mut fields = FStringFields {
            fields: Vec::new(),
            target,
        };
        fields.visit_body(body);
        fields
    }

    /// whether text written at `range` may hold a backslash, which a replacement field before
    /// python 3.12 holds nowhere, not even in a string
    pub fn holds_escapes(&self, range: TextRange) -> bool {
        self.target >= PythonVersion::PY312 || self.quotes_around(range).is_empty()
    }

    /// `value` as a python string literal written at `range` ([`str_literal_in_fields`])
    pub fn str_literal(&self, range: TextRange, value: &str) -> Result<String, UnwritableString> {
        str_literal_in_fields(value, &self.quotes_around(range), self.target)
    }

    /// the quote a string literal holding `text` as it is takes at `range`, where it sits in
    /// a replacement field before python 3.12, which takes no escape ([`str_literal_in_fields`]).
    /// `Ok(None)` anywhere else, where any quote holds anything escaped
    pub fn verbatim_quote(
        &self,
        range: TextRange,
        text: &str,
    ) -> Result<Option<Quote>, UnwritableString> {
        let around = self.quotes_around(range);
        if around.is_empty() || self.target >= PythonVersion::PY312 {
            return Ok(None);
        }
        field_quote(text, &around).map(Some)
    }

    /// `text`, a python expression written at `range`, with each string and bytes literal in
    /// it spelled as [`Self::str_literal`] spells it there. `unwritable` answers for a literal
    /// no spelling there can hold, with its value
    ///
    /// outside a replacement field, and from python 3.12 on, `text` is returned as it is
    pub fn respell<E>(
        &self,
        range: TextRange,
        text: &str,
        mut unwritable: impl FnMut(&LiteralValue, UnwritableString) -> Result<String, E>,
    ) -> Result<String, E> {
        let around = self.quotes_around(range);
        if around.is_empty() || self.target >= PythonVersion::PY312 {
            return Ok(text.to_owned());
        }
        let Ok(parsed) = parse_expression(text) else {
            return Ok(text.to_owned());
        };
        let mut literals = Literals::default();
        literals.visit_expr(parsed.expr());
        let mut out = String::with_capacity(text.len());
        let mut cursor = 0;
        for (literal_range, literal) in literals.found {
            let written = match &literal {
                LiteralValue::Str(value) => str_literal_in_fields(value, &around, self.target),
                LiteralValue::Bytes(value) => bytes_literal_in_fields(value, &around, self.target),
            };
            let spelled = match written {
                Ok(spelled) => spelled,
                Err(why) => unwritable(&literal, why)?,
            };
            out.push_str(&text[cursor..usize::from(literal_range.start())]);
            out.push_str(&spelled);
            cursor = usize::from(literal_range.end());
        }
        out.push_str(&text[cursor..]);
        Ok(out)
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

/// the value of a string or bytes literal
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiteralValue {
    Str(String),
    Bytes(Vec<u8>),
}

impl LiteralValue {
    /// what the value is, to name it in a message
    pub fn kind(&self) -> &'static str {
        match self {
            LiteralValue::Str(_) => "string",
            LiteralValue::Bytes(_) => "bytes",
        }
    }
}

/// a string as it is, but for a control character, which is written escaped, and bytes as
/// python's `repr` writes them
impl fmt::Display for LiteralValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LiteralValue::Str(value) => value.chars().try_for_each(|character| {
                if character.is_control() {
                    write!(f, "{}", character.escape_debug())
                } else {
                    write!(f, "{character}")
                }
            }),
            LiteralValue::Bytes(value) => {
                let quote = if value.contains(&b'\'') && !value.contains(&b'"') {
                    '"'
                } else {
                    '\''
                };
                write!(f, "b{quote}")?;
                for byte in value {
                    match byte {
                        b'\\' => f.write_str("\\\\")?,
                        b'\t' => f.write_str("\\t")?,
                        b'\n' => f.write_str("\\n")?,
                        b'\r' => f.write_str("\\r")?,
                        _ if char::from(*byte) == quote => write!(f, "\\{quote}")?,
                        b' '..=b'~' => write!(f, "{}", char::from(*byte))?,
                        _ => write!(f, "\\x{byte:02x}")?,
                    }
                }
                write!(f, "{quote}")
            }
        }
    }
}

/// every string and bytes literal in an expression, an implicit concatenation as one. an
/// f-string's own replacement fields are a context of their own, which no lowering writes a
/// string into, so nothing inside one is respelled
#[derive(Default)]
struct Literals {
    found: Vec<(TextRange, LiteralValue)>,
}

impl<'a> SourceOrderVisitor<'a> for Literals {
    fn visit_expr(&mut self, expr: &'a Expr) {
        match expr {
            Expr::StringLiteral(literal) => self.found.push((
                literal.range(),
                LiteralValue::Str(literal.value.to_str().to_owned()),
            )),
            Expr::BytesLiteral(literal) => self.found.push((
                literal.range(),
                LiteralValue::Bytes(literal.value.bytes().collect()),
            )),
            Expr::FString(_) | Expr::TString(_) => {}
            _ => walk_expr(self, expr),
        }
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
    let quote = field_quote(value, around)?;
    Ok(format!("{0}{value}{0}", quote.as_char()))
}

/// the quote a string literal holding `value` as it is, with no escape, takes in a
/// replacement field of f-strings quoted with each of `around` before python 3.12
fn field_quote(value: &str, around: &[Quote]) -> Result<Quote, UnwritableString> {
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
    Ok(quote)
}

/// [`str_literal_in_fields`] for a bytes literal, which is written with its bytes as they
/// are, so it holds only printable ascii
fn bytes_literal_in_fields(
    value: &[u8],
    around: &[Quote],
    target: PythonVersion,
) -> Result<String, UnwritableString> {
    if let Some(byte) = value
        .iter()
        .find(|byte| !(byte.is_ascii_graphic() || **byte == b' '))
    {
        return Err(UnwritableString::Escape(char::from(*byte)));
    }
    let text = value.iter().copied().map(char::from).collect::<String>();
    str_literal_in_fields(&text, around, target).map(|spelled| format!("b{spelled}"))
}

#[cfg(test)]
mod tests {
    use ruff_python_ast::PythonVersion;
    use ruff_python_ast::str::Quote;

    use super::{LiteralValue, UnwritableString, str_literal_in_fields};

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

    #[test]
    fn bytes_are_shown_as_python_writes_them() {
        let shown = |value: &[u8]| LiteralValue::Bytes(value.to_vec()).to_string();
        assert_eq!(shown(b"q"), "b'q'");
        assert_eq!(shown(b"it's"), "b\"it's\"");
        assert_eq!(shown(b"'\""), "b'\\'\"'");
        assert_eq!(shown(b"a\\b\n\x00\xff"), "b'a\\\\b\\n\\x00\\xff'");
    }
}
