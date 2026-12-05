//! Parsing of string literals, bytes literals, and implicit string concatenation.

use bstr::ByteSlice;
use std::fmt;

use ruff_python_ast::str::{Dedent, DedentError, dedent, normalize_newlines};
use ruff_python_ast::token::TokenKind;
use ruff_python_ast::{self as ast, AnyStringFlags, AtomicNodeIndex, Expr, StringFlags};
use ruff_text_size::{Ranged, TextRange, TextSize};

use crate::error::{LexicalError, LexicalErrorType};

#[derive(Debug)]
pub(crate) enum StringType {
    Str(ast::StringLiteral),
    Bytes(ast::BytesLiteral),
    FString(ast::FString),
    TString(ast::TString),
}

impl Ranged for StringType {
    fn range(&self) -> TextRange {
        match self {
            Self::Str(node) => node.range(),
            Self::Bytes(node) => node.range(),
            Self::FString(node) => node.range(),
            Self::TString(node) => node.range(),
        }
    }
}

impl From<StringType> for Expr {
    fn from(string: StringType) -> Self {
        match string {
            StringType::Str(node) => Expr::from(node),
            StringType::Bytes(node) => Expr::from(node),
            StringType::FString(node) => Expr::from(node),
            StringType::TString(node) => Expr::from(node),
        }
    }
}

impl StringType {
    /// basedpython: this string as the program holds it once a lone triple-quoted
    /// string is [auto-dedented](https://docs.basedpython.org/features/dedent-strings),
    /// and why it cannot be when it has the shape of a dedented string but no reading as
    /// one, in which case it is left as written
    ///
    /// the transpiler strips the indent from the text the string is written as,
    /// and python reads what is left, so the value here is the one read from the
    /// text the dedent keeps. only values change: every node keeps the range it
    /// was written at, since the text the dedent drops is still in the file.
    /// a bytes literal is not dedented, and neither is a string written as
    /// several adjacent literals, so the caller passes only a lone one
    pub(crate) fn dedented(self, source: &str) -> (Self, Option<DedentError>) {
        let (range, flags, fields) = match &self {
            // a string whose escapes do not read has already been reported, and has no
            // value to dedent
            StringType::Str(literal) if literal.flags.is_invalid() => return (self, None),
            StringType::Str(literal) => (
                literal.range,
                AnyStringFlags::from(literal.flags),
                Vec::new(),
            ),
            StringType::FString(fstring) => (
                fstring.range,
                AnyStringFlags::from(fstring.flags),
                replacement_fields(&fstring.elements),
            ),
            StringType::TString(tstring) => (
                tstring.range,
                AnyStringFlags::from(tstring.flags),
                replacement_fields(&tstring.elements),
            ),
            StringType::Bytes(_) => return (self, None),
        };
        let runs = match dedent(source, range, flags, &fields) {
            Dedent::Unchanged => return (self, None),
            Dedent::Invalid(error) => return (self, Some(error)),
            Dedent::Runs { runs, .. } => runs,
        };
        let dedented = match self {
            StringType::Str(mut literal) => {
                let content = literal.content_range();
                let text = text_of(source, &runs, content);
                if let Ok(StringType::Str(dedented)) =
                    StringParser::new(&text, flags, content.start(), literal.range).parse()
                {
                    literal.value = dedented.value;
                }
                StringType::Str(literal)
            }
            StringType::FString(mut fstring) => {
                dedent_literal_elements(source, &runs, flags, &mut fstring.elements);
                StringType::FString(fstring)
            }
            StringType::TString(mut tstring) => {
                dedent_literal_elements(source, &runs, flags, &mut tstring.elements);
                StringType::TString(tstring)
            }
            StringType::Bytes(_) => self,
        };
        (dedented, None)
    }
}

/// where the replacement fields of an f- or t-string are written, braces included
fn replacement_fields(elements: &ast::InterpolatedStringElements) -> Vec<TextRange> {
    elements.interpolations().map(Ranged::range).collect()
}

/// the text of `within` that `runs` keep. each run ends its own line, so a `\r` ending one is
/// no part of a `\r\n` with the `\n` the next one is
fn text_of(source: &str, runs: &[TextRange], within: TextRange) -> String {
    runs.iter()
        .filter_map(|run| run.intersect(within))
        .map(|kept| normalize_newlines(&source[kept]))
        .collect()
}

/// read again each literal element of an f- or t-string from the text the dedent
/// keeps of it. a replacement field is code, its format spec included, which the
/// dedent leaves as written, so only the literal elements of the string itself change
fn dedent_literal_elements(
    source: &str,
    runs: &[TextRange],
    flags: AnyStringFlags,
    elements: &mut ast::InterpolatedStringElements,
) {
    for element in elements.iter_mut() {
        if let ast::InterpolatedStringElement::Literal(literal) = element {
            let text = text_of(source, runs, literal.range);
            if text != source[literal.range]
                && let Ok(dedented) =
                    StringParser::new(&text, flags, literal.range.start(), literal.range)
                        .parse_interpolated_string_middle()
            {
                literal.value = dedented.value;
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InterpolatedStringKind {
    FString,
    TString,
}

impl InterpolatedStringKind {
    #[inline]
    pub(crate) const fn start_token(self) -> TokenKind {
        match self {
            InterpolatedStringKind::FString => TokenKind::FStringStart,
            InterpolatedStringKind::TString => TokenKind::TStringStart,
        }
    }

    #[inline]
    pub(crate) const fn middle_token(self) -> TokenKind {
        match self {
            InterpolatedStringKind::FString => TokenKind::FStringMiddle,
            InterpolatedStringKind::TString => TokenKind::TStringMiddle,
        }
    }

    #[inline]
    pub(crate) const fn end_token(self) -> TokenKind {
        match self {
            InterpolatedStringKind::FString => TokenKind::FStringEnd,
            InterpolatedStringKind::TString => TokenKind::TStringEnd,
        }
    }
}

impl fmt::Display for InterpolatedStringKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InterpolatedStringKind::FString => f.write_str("f-string"),
            InterpolatedStringKind::TString => f.write_str("t-string"),
        }
    }
}

enum EscapedChar {
    Literal(char),
    Escape(char),
}

/// Returns source ranges of recognized backslash escapes in a string or bytes
/// literal, or a literal part of an f-string or t-string.
/// Skips malformed escapes.
pub fn escape_sequence_ranges(
    source: &str,
    range: TextRange,
    flags: AnyStringFlags,
) -> impl Iterator<Item = TextRange> + '_ {
    let text = &source[range];
    let mut backslashes = text
        .bytes()
        .enumerate()
        .filter_map(|(index, byte)| (byte == b'\\').then_some(index))
        .peekable();

    std::iter::from_fn(move || {
        if flags.is_raw_string() {
            return None;
        }

        while let Some(index) = backslashes.next() {
            // Only \\ can contain a second backslash. Bound the parser at the
            // next candidate so even an unfinished \N{... stops there.
            backslashes.next_if_eq(&(index + 1));
            let end = backslashes.peek().copied().unwrap_or(text.len());

            let mut parser = StringParser::new(&text[..end], flags, range.start(), range);
            parser.skip_bytes(index + 1);

            // A line continuation consumes the escape without producing a character.
            if let Ok(Some(EscapedChar::Literal(_)) | None) = parser.parse_escaped_char() {
                return Some(TextRange::new(
                    parser.compute_position(index),
                    parser.position(),
                ));
            }
        }

        None
    })
}

struct StringParser<'src> {
    /// The raw content of the string e.g., the `foo` part in `"foo"`.
    source: &'src str,
    /// Current position of the parser in the source.
    cursor: usize,
    /// Flags that can be used to query information about the string.
    flags: AnyStringFlags,
    /// The location of the first character in the source from the start of the file.
    offset: TextSize,
    /// The range of the string literal.
    range: TextRange,
}

impl<'src> StringParser<'src> {
    fn new(source: &'src str, flags: AnyStringFlags, offset: TextSize, range: TextRange) -> Self {
        Self {
            source,
            cursor: 0,
            flags,
            offset,
            range,
        }
    }

    #[inline]
    fn skip_bytes(&mut self, bytes: usize) -> &str {
        let skipped_str = &self.source[self.cursor..self.cursor + bytes];
        self.cursor += bytes;
        skipped_str
    }

    /// Returns the current position of the parser considering the offset.
    #[inline]
    fn position(&self) -> TextSize {
        self.compute_position(self.cursor)
    }

    /// Computes the position of the cursor considering the offset.
    #[inline]
    fn compute_position(&self, cursor: usize) -> TextSize {
        self.offset + TextSize::try_from(cursor).unwrap()
    }

    /// Returns the next byte in the string, if there is one.
    ///
    /// # Panics
    ///
    /// When the next byte is a part of a multi-byte character.
    #[inline]
    fn next_byte(&mut self) -> Option<u8> {
        self.source.as_bytes()[self.cursor..].first().map(|&byte| {
            self.cursor += 1;
            byte
        })
    }

    #[inline]
    fn next_char(&mut self) -> Option<char> {
        self.source[self.cursor..].chars().next().inspect(|c| {
            self.cursor += c.len_utf8();
        })
    }

    #[inline]
    fn peek_byte(&self) -> Option<u8> {
        self.source.as_bytes()[self.cursor..].first().copied()
    }

    fn parse_unicode_literal<const N: usize>(&mut self) -> Result<char, LexicalError> {
        let mut value = 0;
        for _ in 0..N {
            let Some(digit) = self
                .peek_byte()
                .and_then(|byte| char::from(byte).to_digit(16))
            else {
                let start = self.position();
                self.next_char();
                return Err(LexicalError::new(
                    LexicalErrorType::UnicodeError,
                    TextRange::new(start, self.position()),
                ));
            };
            self.cursor += 1;
            value = (value << 4) | digit;
        }
        match value {
            0xD800..=0xDFFF => Ok(std::char::REPLACEMENT_CHARACTER),
            _ => std::char::from_u32(value).ok_or(LexicalError::new(
                LexicalErrorType::UnicodeError,
                TextRange::empty(self.position()),
            )),
        }
    }

    fn parse_octet(&mut self, o: u8) -> char {
        let mut radix_bytes = [o, 0, 0];
        let mut len = 1;

        while len < 3 {
            let Some(b'0'..=b'7') = self.peek_byte() else {
                break;
            };

            radix_bytes[len] = self.next_byte().unwrap();
            len += 1;
        }

        // OK because radix_bytes is always going to be in the ASCII range.
        let radix_str = std::str::from_utf8(&radix_bytes[..len]).expect("ASCII bytes");
        let value = u32::from_str_radix(radix_str, 8).unwrap();
        char::from_u32(value).unwrap()
    }

    fn parse_unicode_name(&mut self) -> Result<char, LexicalError> {
        let start_pos = self.position();
        let Some('{') = self.next_char() else {
            return Err(LexicalError::new(
                LexicalErrorType::MissingUnicodeLbrace,
                TextRange::empty(start_pos),
            ));
        };

        let start_pos = self.position();
        let Some(close_idx) = self.source[self.cursor..].find('}') else {
            return Err(LexicalError::new(
                LexicalErrorType::MissingUnicodeRbrace,
                TextRange::empty(self.compute_position(self.source.len())),
            ));
        };

        let name_and_ending = self.skip_bytes(close_idx + 1);
        let name = &name_and_ending[..name_and_ending.len() - 1];

        unicode_names2::character(name).ok_or_else(|| {
            LexicalError::new(
                LexicalErrorType::UnicodeError,
                // The cursor is right after the `}` character, so we subtract 1 to get the correct
                // range of the unicode name.
                TextRange::new(
                    start_pos,
                    self.compute_position(self.cursor - '}'.len_utf8()),
                ),
            )
        })
    }

    /// Parse an escaped character, returning the new character.
    fn parse_escaped_char(&mut self) -> Result<Option<EscapedChar>, LexicalError> {
        let Some(first_char) = self.next_char() else {
            // TODO: check when this error case happens
            return Err(LexicalError::new(
                LexicalErrorType::StringError,
                TextRange::empty(self.position()),
            ));
        };

        let new_char = match first_char {
            '\\' => '\\',
            '\'' => '\'',
            '\"' => '"',
            'a' => '\x07',
            'b' => '\x08',
            'f' => '\x0c',
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            'v' => '\x0b',
            o @ '0'..='7' => self.parse_octet(o as u8),
            'x' => self.parse_unicode_literal::<2>()?,
            'u' if !self.flags.is_byte_string() => self.parse_unicode_literal::<4>()?,
            'U' if !self.flags.is_byte_string() => self.parse_unicode_literal::<8>()?,
            'N' if !self.flags.is_byte_string() => self.parse_unicode_name()?,
            // Special cases where the escape sequence is not a single character
            '\n' => return Ok(None),
            '\r' => {
                if self.peek_byte() == Some(b'\n') {
                    self.next_byte();
                }

                return Ok(None);
            }
            _ => return Ok(Some(EscapedChar::Escape(first_char))),
        };

        Ok(Some(EscapedChar::Literal(new_char)))
    }

    fn parse_interpolated_string_middle(
        mut self,
    ) -> Result<ast::InterpolatedStringLiteralElement, LexicalError> {
        // Fast-path: if the f-string or t-string doesn't contain any escape sequences, return the literal.
        let Some(mut index) = memchr::memchr3(b'{', b'}', b'\\', self.source.as_bytes()) else {
            return Ok(ast::InterpolatedStringLiteralElement {
                value: normalize_newlines(self.source).into(),
                range: self.range,
                node_index: AtomicNodeIndex::NONE,
            });
        };

        let mut value = String::with_capacity(self.source.len());
        loop {
            // Add the characters before the escape sequence (or curly brace) to the string.
            let before_with_slash_or_brace = self.skip_bytes(index + 1);
            let before = &before_with_slash_or_brace[..before_with_slash_or_brace.len() - 1];
            value.push_str(&normalize_newlines(before));

            // Add the escaped character to the string.
            match self.source.as_bytes()[self.cursor - 1] {
                // If there are any curly braces inside a `F/TStringMiddle` token,
                // then they were escaped (i.e. `{{` or `}}`). This means that
                // the raw source contains a doubled brace, but the literal value only
                // contains one brace.
                brace @ (b'{' | b'}') => {
                    if self.peek_byte() == Some(brace) {
                        self.next_byte();
                    }
                    value.push(char::from(brace));
                }
                // We can encounter a `\` as the last character in a `F/TStringMiddle`
                // token which is valid in this context. For example,
                //
                // ```python
                // f"\{foo} \{bar:\}"
                // # ^     ^^     ^
                // ```
                //
                // Here, the `F/TStringMiddle` token content will be "\" and " \"
                // which is invalid if we look at the content in isolation:
                //
                // ```python
                // "\"
                // ```
                //
                // However, the content is syntactically valid in the context of
                // the f/t-string because it's a substring of the entire f/t-string.
                // This is still an invalid escape sequence, but we don't want to
                // raise a syntax error as is done by the CPython parser. It might
                // be supported in the future, refer to point 3: https://peps.python.org/pep-0701/#rejected-ideas
                b'\\' => {
                    if !self.flags.is_raw_string() && self.peek_byte().is_some() {
                        if let Some(brace @ (b'{' | b'}')) = self.peek_byte()
                            && self.source.as_bytes().get(self.cursor + 1).copied() == Some(brace)
                        {
                            // Leave the doubled brace for the next iteration to collapse.
                            value.push('\\');
                        } else {
                            match self.parse_escaped_char()? {
                                None => {}
                                Some(EscapedChar::Literal(c)) => value.push(c),
                                Some(EscapedChar::Escape(c)) => {
                                    value.push('\\');
                                    value.push(c);
                                }
                            }
                        }
                    } else {
                        value.push('\\');
                    }
                }
                ch => {
                    unreachable!("Expected '{{', '}}', or '\\' but got {:?}", ch);
                }
            }

            let Some(next_index) =
                memchr::memchr3(b'{', b'}', b'\\', &self.source.as_bytes()[self.cursor..])
            else {
                // Add the rest of the string to the value.
                let rest = &self.source[self.cursor..];
                value.push_str(&normalize_newlines(rest));
                break;
            };

            index = next_index;
        }

        Ok(ast::InterpolatedStringLiteralElement {
            value: value.into_boxed_str(),
            range: self.range,
            node_index: AtomicNodeIndex::NONE,
        })
    }

    fn parse_bytes(mut self) -> Result<StringType, LexicalError> {
        if let Some(index) = self.source.as_bytes().find_non_ascii_byte() {
            let ch = self.source.chars().nth(index).unwrap();
            return Err(LexicalError::new(
                LexicalErrorType::InvalidByteLiteral,
                TextRange::at(
                    self.compute_position(index),
                    TextSize::try_from(ch.len_utf8()).unwrap(),
                ),
            ));
        }

        let bytes = self.source.as_bytes();
        let mut next_escape = if self.flags.is_raw_string() {
            None
        } else {
            memchr::memchr(b'\\', bytes)
        };
        if next_escape.is_none() {
            return Ok(StringType::Bytes(ast::BytesLiteral {
                value: normalize_newlines(self.source).as_bytes().into(),
                range: self.range,
                flags: self.flags.into(),
                node_index: AtomicNodeIndex::NONE,
            }));
        }

        let mut value = Vec::with_capacity(bytes.len());
        while let Some(offset) = next_escape {
            let escape = self.cursor + offset;
            value.extend_from_slice(
                normalize_newlines(&self.source[self.cursor..escape]).as_bytes(),
            );
            self.cursor = escape;

            // Binary data often contains long runs of adjacent escapes. Only
            // search for the next backslash when there's literal text to copy.
            while self.peek_byte() == Some(b'\\') {
                self.cursor += 1;
                match self.parse_escaped_char()? {
                    None => {}
                    Some(EscapedChar::Literal(c)) => value.push(c as u8),
                    Some(EscapedChar::Escape(c)) => {
                        value.push(b'\\');
                        value.push(c as u8);
                    }
                }
            }
            next_escape = memchr::memchr(b'\\', &bytes[self.cursor..]);
        }
        value.extend_from_slice(normalize_newlines(&self.source[self.cursor..]).as_bytes());

        Ok(StringType::Bytes(ast::BytesLiteral {
            value: value.into_boxed_slice(),
            range: self.range,
            flags: self.flags.into(),
            node_index: AtomicNodeIndex::NONE,
        }))
    }

    fn parse_string(mut self) -> Result<StringType, LexicalError> {
        if self.flags.is_raw_string() {
            // For raw strings, no escaping is necessary.
            return Ok(StringType::Str(ast::StringLiteral {
                value: normalize_newlines(self.source).into(),
                range: self.range,
                flags: self.flags.into(),
                node_index: AtomicNodeIndex::NONE,
            }));
        }

        let Some(mut escape) = memchr::memchr(b'\\', self.source.as_bytes()) else {
            // If the string doesn't contain any escape sequences, return the owned string.
            return Ok(StringType::Str(ast::StringLiteral {
                value: normalize_newlines(self.source).into(),
                range: self.range,
                flags: self.flags.into(),
                node_index: AtomicNodeIndex::NONE,
            }));
        };

        // If the string contains escape sequences, we need to parse them.
        let mut value = String::with_capacity(self.source.len());

        loop {
            // Add the characters before the escape sequence to the string.
            let before_with_slash = self.skip_bytes(escape + 1);
            let before = &before_with_slash[..before_with_slash.len() - 1];
            value.push_str(&normalize_newlines(before));

            // Add the escaped character to the string.
            match self.parse_escaped_char()? {
                None => {}
                Some(EscapedChar::Literal(c)) => value.push(c),
                Some(EscapedChar::Escape(c)) => {
                    value.push('\\');
                    value.push(c);
                }
            }

            let Some(next_escape) = self.source[self.cursor..].find('\\') else {
                // Add the rest of the string to the value.
                let rest = &self.source[self.cursor..];
                value.push_str(&normalize_newlines(rest));
                break;
            };

            // Update the position of the next escape sequence.
            escape = next_escape;
        }

        Ok(StringType::Str(ast::StringLiteral {
            value: value.into_boxed_str(),
            range: self.range,
            flags: self.flags.into(),
            node_index: AtomicNodeIndex::NONE,
        }))
    }

    fn parse(self) -> Result<StringType, LexicalError> {
        if self.flags.is_byte_string() {
            self.parse_bytes()
        } else {
            self.parse_string()
        }
    }
}

pub(crate) fn parse_string_literal(
    source: &str,
    flags: AnyStringFlags,
    range: TextRange,
) -> Result<StringType, LexicalError> {
    StringParser::new(source, flags, range.start() + flags.opener_len(), range).parse()
}

pub(crate) fn parse_interpolated_string_literal_element(
    source: &str,
    flags: AnyStringFlags,
    range: TextRange,
) -> Result<ast::InterpolatedStringLiteralElement, LexicalError> {
    StringParser::new(source, flags, range.start(), range).parse_interpolated_string_middle()
}

#[cfg(test)]
mod tests {
    use ruff_python_ast::Suite;

    use crate::error::LexicalErrorType;
    use crate::{InterpolatedStringErrorType, ParseError, ParseErrorType, Parsed, parse_module};

    const WINDOWS_EOL: &str = "\r\n";
    const MAC_EOL: &str = "\r";
    const UNIX_EOL: &str = "\n";

    /// the value of each string statement of `source`, its literal text for an
    /// f-string, parsed as a `.by` file when `basedpython`
    fn string_values(source: &str, basedpython: bool) -> Vec<String> {
        let source_type = if basedpython {
            ruff_python_ast::PySourceType::BasedPython
        } else {
            ruff_python_ast::PySourceType::Python
        };
        let parsed = crate::parse_unchecked_source(source, source_type);
        parsed
            .suite()
            .iter()
            .filter_map(|stmt| match &*stmt.as_expr_stmt()?.value {
                ruff_python_ast::Expr::StringLiteral(string) => Some(string.value.to_string()),
                ruff_python_ast::Expr::FString(string) => Some(
                    string
                        .value
                        .elements()
                        .filter_map(|element| Some(&*element.as_literal()?.value))
                        .collect(),
                ),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn basedpython_reads_a_lone_triple_quoted_string_dedented() {
        let source = r#""""
    a
      \t
    """
r'''
  \d
  '''
f"""
    {x}
    b
    """
"""
    a
    """ "b"
"#;
        assert_eq!(
            string_values(source, true),
            ["a\n  \t", r"\d", "\nb", "\n    a\n    b"]
        );
        assert_eq!(
            string_values(source, false),
            [
                "\n    a\n      \t\n    ",
                "\n  \\d\n  ",
                "\n    \n    b\n    ",
                "\n    a\n    b"
            ]
        );
    }

    /// python reads source with every line ending as `\n`, so a string holds `\n` wherever
    /// its text ends a line with `\r\n` or a lone `\r`. an escaped `\r` is a carriage return
    #[test]
    fn a_string_holds_every_line_ending_as_a_newline() {
        let source = "'''a\r\nb\rc'''\r\nr'''a\r\nb'''\r\nf'''{x}a\r\nb'''\r\n'''\\r\\n\r\n'''\r\n";
        assert_eq!(
            string_values(source, false),
            ["a\nb\nc", "a\nb", "a\nb", "\r\n\n"]
        );
        let bytes = crate::parse_unchecked_source(
            "b'''a\r\nb'''\r\n",
            ruff_python_ast::PySourceType::Python,
        );
        let ruff_python_ast::Expr::BytesLiteral(literal) = &*bytes.suite()[0]
            .as_expr_stmt()
            .expect("an expression statement")
            .value
        else {
            panic!("a bytes literal")
        };
        assert_eq!(literal.value.bytes().collect::<Vec<u8>>(), b"a\nb");
    }

    /// a source whose lines end with `\r\n` is dedented as one whose lines end with `\n` is
    #[test]
    fn basedpython_dedents_a_string_whatever_its_line_endings() {
        let source =
            "'''\r\n    a\r\n      b\r\n    '''\r\nf'''\r\n    {x}a\r\n    b\r\n    '''\r\n";
        assert_eq!(string_values(source, true), ["a\n  b", "a\nb"]);
        // what is left of a blank line is its line ending, which a `\r` ending the line before
        // it does not read as its own
        assert_eq!(
            string_values("'''\n    a\r   \n    b\n    '''\n", true),
            ["a\n\nb"]
        );
    }

    /// the errors parsing `source` as a `.by` file reports, each with the text it points at
    fn basedpython_errors(source: &str) -> Vec<(String, &str)> {
        crate::parse_unchecked_source(source, ruff_python_ast::PySourceType::BasedPython)
            .errors()
            .iter()
            .map(|error| (error.error.to_string(), &source[error.location]))
            .collect()
    }

    #[test]
    fn basedpython_rejects_a_string_it_cannot_dedent() {
        assert_eq!(
            basedpython_errors("'''\n  a\n    '''\n"),
            [(
                "closing `'''` is indented more than the content of the triple-quoted string"
                    .to_owned(),
                "'''"
            )]
        );
        let continuation = "a line continuation cannot end the last line of a dedented string, \
            whose newline the dedent drops";
        for source in [
            "\"\"\"\n    a\\\n    \"\"\"\n",
            "\"\"\"\n    a\\\\\\\n    \"\"\"\n",
            "f\"\"\"\n    {x}\\\n    \"\"\"\n",
            "t\"\"\"\n    {x}\\\n    \"\"\"\n",
        ] {
            assert_eq!(
                basedpython_errors(source),
                [(continuation.to_owned(), "\\")],
                "{source:?}"
            );
        }
        for source in [
            "\"\"\"\n    a\\\\\n    \"\"\"\n",
            "r\"\"\"\n    a\\\n    \"\"\"\n",
            "\"\"\"\n    a\\\n    b\n    \"\"\"\n",
        ] {
            assert_eq!(basedpython_errors(source), [], "{source:?}");
        }
    }

    fn parse_suite(source: &str) -> Result<Suite, ParseError> {
        parse_module(source).map(Parsed::into_suite)
    }

    fn nested_format_spec(prefix: char, depth: usize) -> String {
        let mut replacement_field = String::from("{spec}");
        for _ in 0..depth {
            replacement_field = format!("{{foo:{replacement_field}}}");
        }
        format!(r#"{prefix}"{replacement_field}""#)
    }

    fn string_parser_escaped_eol(eol: &str) -> Suite {
        let source = format!(r"'text \{eol}more text'");
        parse_suite(&source).unwrap()
    }

    #[test]
    fn test_string_parser_escaped_unix_eol() {
        let suite = string_parser_escaped_eol(UNIX_EOL);
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_string_parser_escaped_mac_eol() {
        let suite = string_parser_escaped_eol(MAC_EOL);
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_string_parser_escaped_windows_eol() {
        let suite = string_parser_escaped_eol(WINDOWS_EOL);
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_parse_fstring() {
        let source = r#"f"{a}{ b }{{foo}}""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_parse_fstring_nested_spec() {
        let source = r#"f"{foo:{spec}}""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn parse_fstring_nested_spec_grows_stack() {
        assert!(parse_suite(&nested_format_spec('f', 200)).is_ok());
    }

    #[test]
    fn test_parse_fstring_not_nested_spec() {
        let source = r#"f"{foo:spec}""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_parse_empty_fstring() {
        let source = r#"f"""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_fstring_parse_self_documenting_base() {
        let source = r#"f"{user=}""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_fstring_parse_self_documenting_base_more() {
        let source = r#"f"mix {user=} with text and {second=}""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_fstring_parse_self_documenting_format() {
        let source = r#"f"{user=:>10}""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    fn parse_fstring_error(source: &str) -> InterpolatedStringErrorType {
        parse_suite(source)
            .map_err(|e| match e.error {
                ParseErrorType::Lexical(LexicalErrorType::FStringError(e)) => e,
                ParseErrorType::FStringError(e) => e,
                e => unreachable!("Expected FStringError: {:?}", e),
            })
            .expect_err("Expected error")
    }

    #[test]
    fn test_parse_invalid_fstring() {
        use InterpolatedStringErrorType::{InvalidConversionFlag, LambdaWithoutParentheses};

        assert_eq!(parse_fstring_error(r#"f"{5!x}""#), InvalidConversionFlag);
        assert_eq!(
            parse_fstring_error("f'{lambda x:{x}}'"),
            LambdaWithoutParentheses
        );
        // NOTE: The parser produces the `LambdaWithoutParentheses` for this case, but
        // since the parser only return the first error to maintain compatibility with
        // the rest of the codebase, this test case fails. The `LambdaWithoutParentheses`
        // error appears after the unexpected `FStringMiddle` token, which is between the
        // `:` and the `{`.
        // assert_eq!(parse_fstring_error("f'{lambda x: {x}}'"), LambdaWithoutParentheses);
        assert!(parse_suite(r#"f"{class}""#).is_err());
    }

    #[test]
    fn test_parse_fstring_not_equals() {
        let source = r#"f"{1 != 2}""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_parse_fstring_equals() {
        let source = r#"f"{42 == 42}""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_parse_fstring_self_doc_prec_space() {
        let source = r#"f"{x   =}""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_parse_fstring_self_doc_trailing_space() {
        let source = r#"f"{x=   }""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_parse_fstring_yield_expr() {
        let source = r#"f"{yield}""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_parse_tstring() {
        let source = r#"t"{a}{ b }{{foo}}""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_parse_tstring_nested_spec() {
        let source = r#"t"{foo:{spec}}""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn parse_tstring_nested_spec_grows_stack() {
        assert!(parse_suite(&nested_format_spec('t', 200)).is_ok());
    }

    #[test]
    fn test_parse_tstring_not_nested_spec() {
        let source = r#"t"{foo:spec}""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_parse_empty_tstring() {
        let source = r#"t"""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_tstring_parse_self_documenting_base() {
        let source = r#"t"{user=}""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_tstring_parse_self_documenting_base_more() {
        let source = r#"t"mix {user=} with text and {second=}""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_tstring_parse_self_documenting_format() {
        let source = r#"t"{user=:>10}""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    fn parse_tstring_error(source: &str) -> InterpolatedStringErrorType {
        parse_suite(source)
            .map_err(|e| match e.error {
                ParseErrorType::Lexical(LexicalErrorType::TStringError(e)) => e,
                ParseErrorType::TStringError(e) => e,
                e => unreachable!("Expected TStringError: {:?}", e),
            })
            .expect_err("Expected error")
    }

    #[test]
    fn test_parse_invalid_tstring() {
        use InterpolatedStringErrorType::{InvalidConversionFlag, LambdaWithoutParentheses};

        assert_eq!(parse_tstring_error(r#"t"{5!x}""#), InvalidConversionFlag);
        assert_eq!(
            parse_tstring_error("t'{lambda x:{x}}'"),
            LambdaWithoutParentheses
        );
        // NOTE: The parser produces the `LambdaWithoutParentheses` for this case, but
        // since the parser only return the first error to maintain compatibility with
        // the rest of the codebase, this test case fails. The `LambdaWithoutParentheses`
        // error appears after the unexpected `tStringMiddle` token, which is between the
        // `:` and the `{`.
        // assert_eq!(parse_tstring_error("f'{lambda x: {x}}'"), LambdaWithoutParentheses);
        assert!(parse_suite(r#"t"{class}""#).is_err());
    }

    #[test]
    fn test_parse_tstring_not_equals() {
        let source = r#"t"{1 != 2}""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_parse_tstring_equals() {
        let source = r#"t"{42 == 42}""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_parse_tstring_self_doc_prec_space() {
        let source = r#"t"{x   =}""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_parse_tstring_self_doc_trailing_space() {
        let source = r#"t"{x=   }""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_parse_tstring_yield_expr() {
        let source = r#"t"{yield}""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_parse_string_concat() {
        let source = "'Hello ' 'world'";
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_parse_u_string_concat_1() {
        let source = "'Hello ' u'world'";
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_parse_u_string_concat_2() {
        let source = "u'Hello ' 'world'";
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_parse_f_string_concat_1() {
        let source = "'Hello ' f'world'";
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_parse_f_string_concat_2() {
        let source = "'Hello ' f'world'";
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_parse_f_string_concat_3() {
        let source = "'Hello ' f'world{\"!\"}'";
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_parse_f_string_concat_4() {
        let source = "'Hello ' f'world{\"!\"}' 'again!'";
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_parse_u_f_string_concat_1() {
        let source = "u'Hello ' f'world'";
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_parse_u_f_string_concat_2() {
        let source = "u'Hello ' f'world' '!'";
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_parse_t_string_concat_1_error() {
        let source = "'Hello ' t'world'";
        let suite = parse_suite(source).unwrap_err();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_parse_t_string_concat_2_error() {
        let source = "'Hello ' t'world'";
        let suite = parse_suite(source).unwrap_err();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_parse_t_string_concat_3_error() {
        let source = "'Hello ' t'world{\"!\"}'";
        let suite = parse_suite(source).unwrap_err();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_parse_t_string_concat_4_error() {
        let source = "'Hello ' t'world{\"!\"}' 'again!'";
        let suite = parse_suite(source).unwrap_err();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_parse_u_t_string_concat_1_error() {
        let source = "u'Hello ' t'world'";
        let suite = parse_suite(source).unwrap_err();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_parse_u_t_string_concat_2_error() {
        let source = "u'Hello ' t'world' '!'";
        let suite = parse_suite(source).unwrap_err();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_parse_f_t_string_concat_1_error() {
        let source = "f'Hello ' t'world'";
        let suite = parse_suite(source).unwrap_err();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_parse_f_t_string_concat_2_error() {
        let source = "f'Hello ' t'world' '!'";
        let suite = parse_suite(source).unwrap_err();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_parse_string_triple_quotes_with_kind() {
        let source = "u'''Hello, world!'''";
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_single_quoted_byte() {
        // single quote
        let source = r##"b'\x00\x01\x02\x03\x04\x05\x06\x07\x08\t\n\x0b\x0c\r\x0e\x0f\x10\x11\x12\x13\x14\x15\x16\x17\x18\x19\x1a\x1b\x1c\x1d\x1e\x1f !"#$%&\'()*+,-./0123456789:;<=>?@ABCDEFGHIJKLMNOPQRSTUVWXYZ[\\]^_`abcdefghijklmnopqrstuvwxyz{|}~\x7f\x80\x81\x82\x83\x84\x85\x86\x87\x88\x89\x8a\x8b\x8c\x8d\x8e\x8f\x90\x91\x92\x93\x94\x95\x96\x97\x98\x99\x9a\x9b\x9c\x9d\x9e\x9f\xa0\xa1\xa2\xa3\xa4\xa5\xa6\xa7\xa8\xa9\xaa\xab\xac\xad\xae\xaf\xb0\xb1\xb2\xb3\xb4\xb5\xb6\xb7\xb8\xb9\xba\xbb\xbc\xbd\xbe\xbf\xc0\xc1\xc2\xc3\xc4\xc5\xc6\xc7\xc8\xc9\xca\xcb\xcc\xcd\xce\xcf\xd0\xd1\xd2\xd3\xd4\xd5\xd6\xd7\xd8\xd9\xda\xdb\xdc\xdd\xde\xdf\xe0\xe1\xe2\xe3\xe4\xe5\xe6\xe7\xe8\xe9\xea\xeb\xec\xed\xee\xef\xf0\xf1\xf2\xf3\xf4\xf5\xf6\xf7\xf8\xf9\xfa\xfb\xfc\xfd\xfe\xff'"##;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_double_quoted_byte() {
        // double quote
        let source = r##"b"\x00\x01\x02\x03\x04\x05\x06\x07\x08\t\n\x0b\x0c\r\x0e\x0f\x10\x11\x12\x13\x14\x15\x16\x17\x18\x19\x1a\x1b\x1c\x1d\x1e\x1f !\"#$%&'()*+,-./0123456789:;<=>?@ABCDEFGHIJKLMNOPQRSTUVWXYZ[\\]^_`abcdefghijklmnopqrstuvwxyz{|}~\x7f\x80\x81\x82\x83\x84\x85\x86\x87\x88\x89\x8a\x8b\x8c\x8d\x8e\x8f\x90\x91\x92\x93\x94\x95\x96\x97\x98\x99\x9a\x9b\x9c\x9d\x9e\x9f\xa0\xa1\xa2\xa3\xa4\xa5\xa6\xa7\xa8\xa9\xaa\xab\xac\xad\xae\xaf\xb0\xb1\xb2\xb3\xb4\xb5\xb6\xb7\xb8\xb9\xba\xbb\xbc\xbd\xbe\xbf\xc0\xc1\xc2\xc3\xc4\xc5\xc6\xc7\xc8\xc9\xca\xcb\xcc\xcd\xce\xcf\xd0\xd1\xd2\xd3\xd4\xd5\xd6\xd7\xd8\xd9\xda\xdb\xdc\xdd\xde\xdf\xe0\xe1\xe2\xe3\xe4\xe5\xe6\xe7\xe8\xe9\xea\xeb\xec\xed\xee\xef\xf0\xf1\xf2\xf3\xf4\xf5\xf6\xf7\xf8\xf9\xfa\xfb\xfc\xfd\xfe\xff""##;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_escape_char_in_byte_literal() {
        // backslash does not escape
        let source = r#"b"omkmok\Xaa""#; // spell-checker:ignore omkmok
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_raw_byte_literal_1() {
        let source = r"rb'\x1z'";
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_raw_byte_literal_2() {
        let source = r"rb'\\'";
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_escape_octet() {
        let source = r"b'\43a\4\1234'";
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_fstring_escaped_newline() {
        let source = r#"f"\n{x}""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_fstring_constant_range() {
        let source = r#"f"aaa{bbb}ccc{ddd}eee""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_fstring_unescaped_newline() {
        let source = r#"f"""
{x}""""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_fstring_escaped_character() {
        let source = r#"f"\\{x}""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_raw_fstring() {
        let source = r#"rf"{x}""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_triple_quoted_raw_fstring() {
        let source = r#"rf"""{x}""""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_fstring_line_continuation() {
        let source = r#"rf"\
{x}""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_parse_fstring_nested_string_spec() {
        let source = r#"f"{foo:{''}}""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_parse_fstring_nested_concatenation_string_spec() {
        let source = r#"f"{foo:{'' ''}}""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_tstring_escaped_newline() {
        let source = r#"t"\n{x}""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_tstring_constant_range() {
        let source = r#"t"aaa{bbb}ccc{ddd}eee""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_tstring_unescaped_newline() {
        let source = r#"t"""
{x}""""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_tstring_escaped_character() {
        let source = r#"t"\\{x}""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_raw_tstring() {
        let source = r#"rt"{x}""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_triple_quoted_raw_tstring() {
        let source = r#"rt"""{x}""""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_tstring_line_continuation() {
        let source = r#"rt"\
{x}""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_parse_tstring_nested_string_spec() {
        let source = r#"t"{foo:{''}}""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_parse_tstring_nested_concatenation_string_spec() {
        let source = r#"t"{foo:{'' ''}}""#;
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    /// <https://github.com/astral-sh/ruff/issues/8355>
    #[test]
    fn test_dont_panic_on_8_in_octal_escape() {
        let source = r"bold = '\038[1m'";
        let suite = parse_suite(source).unwrap();
        insta::assert_debug_snapshot!(suite);
    }

    #[test]
    fn test_invalid_unicode_literal() {
        let source = r"'\x1ó34'";
        let error = parse_suite(source).unwrap_err();
        insta::assert_debug_snapshot!(error);
    }

    #[test]
    fn test_missing_unicode_lbrace_error() {
        let source = r"'\N '";
        let error = parse_suite(source).unwrap_err();
        insta::assert_debug_snapshot!(error);
    }

    #[test]
    fn test_missing_unicode_rbrace_error() {
        let source = r"'\N{SPACE'";
        let error = parse_suite(source).unwrap_err();
        insta::assert_debug_snapshot!(error);
    }

    #[test]
    fn test_invalid_unicode_name_error() {
        let source = r"'\N{INVALID}'";
        let error = parse_suite(source).unwrap_err();
        insta::assert_debug_snapshot!(error);
    }

    #[test]
    fn test_invalid_byte_literal_error() {
        let source = r"b'123a𝐁c'";
        let error = parse_suite(source).unwrap_err();
        insta::assert_debug_snapshot!(error);
    }

    macro_rules! test_aliases_parse {
        ($($name:ident: $alias:expr,)*) => {
        $(
            #[test]
            fn $name() {
                let source = format!(r#""\N{{{0}}}""#, $alias);
                let suite = parse_suite(&source).unwrap();
                insta::assert_debug_snapshot!(suite);
            }
        )*
        }
    }

    test_aliases_parse! {
        test_backspace_alias: "BACKSPACE",
        test_bell_alias: "BEL",
        test_carriage_return_alias: "CARRIAGE RETURN",
        test_delete_alias: "DELETE",
        test_escape_alias: "ESCAPE",
        test_form_feed_alias: "FORM FEED",
        test_hts_alias: "HTS",
        test_character_tabulation_with_justification_alias: "CHARACTER TABULATION WITH JUSTIFICATION",
    }
}
