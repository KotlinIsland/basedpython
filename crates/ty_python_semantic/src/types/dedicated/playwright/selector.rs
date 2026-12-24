//! the grammar of playwright's selectors, as far as a selector fails to parse whatever page it is
//! used on
//!
//! a selector is parts joined by `>>`, each `engine=body`, or a body whose engine its first
//! characters say: a quoted string is text, `//` or `..` starts an xpath, and anything else is
//! css. playwright reads css with a parser of its own, in `cssTokenizer` and `cssParser`, before
//! any browser sees it, and this follows that parser, so that what it refuses is refused here
//!
//! an engine that is not playwright's own is not reported, as a project can register one, and
//! neither is the body of any engine but css

/// the pseudo-classes whose arguments playwright reads itself, where it keeps the arguments of
/// any other as they are written
const PLAYWRIGHT_PSEUDO_CLASSES: &[&str] = &[
    "not",
    "is",
    "where",
    "has",
    "scope",
    "light",
    "visible",
    "text",
    "text-matches",
    "text-is",
    "has-text",
    "above",
    "below",
    "right-of",
    "left-of",
    "near",
    "nth-match",
];

/// the engines whose body is another selector, which filter what the part before them found
const NESTED_ENGINES: &[&str] = &[
    "internal:has",
    "internal:has-not",
    "internal:and",
    "internal:or",
    "internal:chain",
    "left-of",
    "right-of",
    "above",
    "below",
    "near",
];

/// what playwright refuses about `selector`, or `None` where it parses. `is_whole` is whether it is
/// all of a selector, and not what a locator puts after its own
pub(super) fn selector_error(selector: &str, is_whole: bool) -> Option<String> {
    check_selector(selector, is_whole).err()
}

/// `text` without the space around it, as javascript's `trim` takes it off
fn trim(text: &str) -> &str {
    text.trim_matches(is_javascript_space)
}

/// javascript counts the byte order mark as space, and not the next line character
fn is_javascript_space(character: char) -> bool {
    character == '\u{feff}' || (character.is_whitespace() && character != '\u{85}')
}

fn check_selector(selector: &str, is_whole: bool) -> Result<(), String> {
    let mut captures = 0;
    for (index, part) in split_parts(selector).into_iter().enumerate() {
        let (engine, body) = engine_and_body(&part);
        let (engine, is_captured) = match engine.strip_prefix('*') {
            Some(engine) => (engine, true),
            None => (engine, false),
        };
        captures += usize::from(is_captured);
        if captures > 1 {
            return Err("only one part of a selector can be marked with `*`".to_owned());
        }
        match engine {
            "css" => check_css(body)?,
            "css:light" => check_css(&format!(":light({body})"))?,
            _ if is_whole && index == 0 && NESTED_ENGINES.contains(&engine) => {
                return Err(format!("`{engine}=` can't be the first part of a selector"));
            }
            _ => {}
        }
    }
    Ok(())
}

/// the parts `>>` separates, where it is not in quotes, each without the space around it
fn split_parts(selector: &str) -> Vec<String> {
    if !selector.contains(">>") {
        return vec![trim(selector).to_owned()];
    }
    let characters: Vec<char> = selector.chars().collect();
    let part = |start: usize, end: usize| {
        let end = end.min(characters.len());
        trim(&characters[start.min(end)..end].iter().collect::<String>()).to_owned()
    };
    let mut parts = Vec::new();
    let mut quote = None;
    let mut start = 0;
    let mut index = 0;
    while let Some(&character) = characters.get(index) {
        if character == '\\' && index + 1 < characters.len() {
            index += 2;
        } else if quote == Some(character) {
            quote = None;
            index += 1;
        } else if quote.is_none()
            && matches!(character, '"' | '\'' | '`')
            && !is_unquoted_text(&characters[start..index])
        {
            quote = Some(character);
            index += 1;
        } else if quote.is_none() && character == '>' && characters.get(index + 1) == Some(&'>') {
            parts.push(part(start, index));
            index += 2;
            start = index;
        } else {
            index += 1;
        }
    }
    parts.push(part(start, index));
    parts
}

/// whether `prefix`, what a part holds so far, is `text=` and the start of text written without
/// quotes, in which a quote is a character like any other
fn is_unquoted_text(prefix: &[char]) -> bool {
    let prefix: String = prefix.iter().collect();
    prefix
        .trim_start_matches(is_javascript_space)
        .strip_prefix("text")
        .and_then(|rest| {
            rest.trim_start_matches(is_javascript_space)
                .strip_prefix('=')
        })
        .is_some_and(|text| {
            !text.is_empty() && !text.contains(['\n', '\r', '\u{2028}', '\u{2029}'])
        })
}

fn engine_and_body(part: &str) -> (&str, &str) {
    if let Some((engine, body)) = part.split_once('=') {
        let engine = trim(engine);
        if !engine.is_empty()
            && engine
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+' | ':' | '*'))
        {
            return (engine, body);
        }
    }
    let is_quoted =
        |quote: char| part.len() > 1 && part.starts_with(quote) && part.ends_with(quote);
    if is_quoted('"') || is_quoted('\'') {
        ("text", part)
    } else if part.trim_start_matches('(').starts_with("//") || part.starts_with("..") {
        ("xpath", part)
    } else {
        ("css", part)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TokenKind {
    Whitespace,
    String,
    Number,
    Hash,
    /// a name, in lowercase
    Ident(String),
    /// a name and the `(` after it, in lowercase
    Function(String),
    Delim(char),
    Colon,
    Comma,
    OpenParen,
    CloseParen,
    OpenSquare,
    CloseSquare,
    /// a token with no place in a selector but in `[...]` or the arguments of a pseudo-class css
    /// itself defines, as the `2n` of `:nth-child(2n)`
    Other,
    /// a token playwright refuses wherever it is
    Unsupported,
}

#[derive(Debug, Clone)]
struct Token {
    kind: TokenKind,
    text: String,
}

/// reads css into tokens, as the css syntax specification and playwright's tokenizer do
struct Tokenizer {
    characters: Vec<char>,
    position: usize,
}

impl Tokenizer {
    fn new(css: &str) -> Self {
        let characters = css
            .replace("\r\n", "\n")
            .chars()
            .map(|character| match character {
                '\r' | '\u{c}' => '\n',
                '\0' => '\u{fffd}',
                character => character,
            })
            .collect();
        Self {
            characters,
            position: 0,
        }
    }

    fn peek(&self, ahead: usize) -> Option<char> {
        self.characters.get(self.position + ahead).copied()
    }

    fn eat(&mut self, expected: char) -> bool {
        let is_next = self.peek(0) == Some(expected);
        self.position += usize::from(is_next);
        is_next
    }

    fn eat_while(&mut self, predicate: impl Fn(char) -> bool) {
        while self.peek(0).is_some_and(&predicate) {
            self.position += 1;
        }
    }

    fn next_token(&mut self) -> Option<Token> {
        self.skip_comments();
        let start = self.position;
        let first = self.peek(0)?;
        let kind = self.token_kind(first);
        Some(Token {
            kind,
            text: self.characters[start..self.position].iter().collect(),
        })
    }

    fn skip_comments(&mut self) {
        while self.peek(0) == Some('/') && self.peek(1) == Some('*') {
            self.position += 2;
            loop {
                if self.peek(0).is_none() {
                    return;
                }
                if self.peek(0) == Some('*') && self.peek(1) == Some('/') {
                    self.position += 2;
                    break;
                }
                self.position += 1;
            }
        }
    }

    fn token_kind(&mut self, first: char) -> TokenKind {
        if self.starts_number() {
            return self.numeric();
        }
        if self.starts_identifier(0) {
            // `-->` starts as a name does, and is a token of its own
            if first == '-' && self.peek(1) == Some('-') && self.peek(2) == Some('>') {
                self.position += 3;
                return TokenKind::Unsupported;
            }
            return self.identifier_like();
        }
        self.position += 1;
        match first {
            _ if is_whitespace(first) => {
                self.eat_while(is_whitespace);
                TokenKind::Whitespace
            }
            '"' | '\'' => self.string(first),
            '#' if self.peek(0).is_some_and(is_name_character) || self.starts_escape(0) => {
                self.name();
                TokenKind::Hash
            }
            '$' | '*' | '^' | '~' | '|' if self.eat('=') => TokenKind::Other,
            '|' if self.eat('|') => TokenKind::Unsupported,
            '<' if self.peek(0) == Some('!')
                && self.peek(1) == Some('-')
                && self.peek(2) == Some('-') =>
            {
                self.position += 3;
                TokenKind::Unsupported
            }
            '@' if self.starts_identifier(0) => {
                self.name();
                TokenKind::Unsupported
            }
            ';' | '{' | '}' => TokenKind::Unsupported,
            '(' => TokenKind::OpenParen,
            ')' => TokenKind::CloseParen,
            '[' => TokenKind::OpenSquare,
            ']' => TokenKind::CloseSquare,
            ',' => TokenKind::Comma,
            ':' => TokenKind::Colon,
            _ => TokenKind::Delim(first),
        }
    }

    /// whether the character `ahead` starts an escape, which only a line break after it stops
    fn starts_escape(&self, ahead: usize) -> bool {
        self.peek(ahead) == Some('\\') && self.peek(ahead + 1) != Some('\n')
    }

    fn starts_identifier(&self, ahead: usize) -> bool {
        match self.peek(ahead) {
            Some('-') => {
                self.peek(ahead + 1)
                    .is_some_and(|next| next == '-' || is_name_start(next))
                    || self.starts_escape(ahead + 1)
            }
            Some('\\') => self.starts_escape(ahead),
            Some(character) => is_name_start(character),
            None => false,
        }
    }

    fn starts_number(&self) -> bool {
        let is_digit = |ahead: usize| self.peek(ahead).is_some_and(|next| next.is_ascii_digit());
        match self.peek(0) {
            Some('+' | '-') => is_digit(1) || (self.peek(1) == Some('.') && is_digit(2)),
            Some('.') => is_digit(1),
            _ => is_digit(0),
        }
    }

    fn numeric(&mut self) -> TokenKind {
        let is_digit = |character: char| character.is_ascii_digit();
        if matches!(self.peek(0), Some('+' | '-')) {
            self.position += 1;
        }
        self.eat_while(is_digit);
        if self.peek(0) == Some('.') && self.peek(1).is_some_and(is_digit) {
            self.position += 1;
            self.eat_while(is_digit);
        }
        if matches!(self.peek(0), Some('e' | 'E')) {
            let sign = usize::from(matches!(self.peek(1), Some('+' | '-')));
            if self.peek(1 + sign).is_some_and(is_digit) {
                self.position += 1 + sign;
                self.eat_while(is_digit);
            }
        }
        if self.starts_identifier(0) {
            self.name();
            TokenKind::Other
        } else if self.eat('%') {
            TokenKind::Unsupported
        } else {
            TokenKind::Number
        }
    }

    fn identifier_like(&mut self) -> TokenKind {
        let name = self.name().to_lowercase();
        if !self.eat('(') {
            return TokenKind::Ident(name);
        }
        if name == "url" {
            let mut ahead = 0;
            while self.peek(ahead).is_some_and(is_whitespace) {
                ahead += 1;
            }
            if !matches!(self.peek(ahead), Some('"' | '\'')) {
                return TokenKind::Unsupported;
            }
        }
        TokenKind::Function(name)
    }

    fn name(&mut self) -> String {
        let mut name = String::new();
        loop {
            match self.peek(0) {
                Some(character) if is_name_character(character) => {
                    self.position += 1;
                    name.push(character);
                }
                _ if self.starts_escape(0) => {
                    self.position += 1;
                    name.push(self.escape());
                }
                _ => return name,
            }
        }
    }

    /// the character an escape stands for, whose `\` is read
    fn escape(&mut self) -> char {
        let Some(first) = self.peek(0) else {
            return '\u{fffd}';
        };
        if !first.is_ascii_hexdigit() {
            self.position += 1;
            return first;
        }
        let mut code = 0;
        for _ in 0..6 {
            let Some(digit) = self.peek(0).and_then(|next| next.to_digit(16)) else {
                break;
            };
            self.position += 1;
            code = code * 16 + digit;
        }
        if self.peek(0).is_some_and(is_whitespace) {
            self.position += 1;
        }
        char::from_u32(code).unwrap_or('\u{fffd}')
    }

    /// a string whose opening quote is read. the end of the selector closes one left open
    fn string(&mut self, quote: char) -> TokenKind {
        while let Some(character) = self.peek(0) {
            if character == '\n' {
                return TokenKind::Unsupported;
            }
            self.position += 1;
            if character == quote {
                break;
            }
            if character == '\\' && !self.eat('\n') && self.peek(0).is_some() {
                self.escape();
            }
        }
        TokenKind::String
    }
}

fn is_whitespace(character: char) -> bool {
    matches!(character, '\n' | '\t' | ' ')
}

fn is_name_start(character: char) -> bool {
    character.is_ascii_alphabetic() || character == '_' || !character.is_ascii()
}

fn is_name_character(character: char) -> bool {
    is_name_start(character) || character.is_ascii_digit() || character == '-'
}

/// an argument of a pseudo-class playwright reads
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Argument {
    Selector,
    /// a string or a number
    Value,
}

struct CssParser {
    tokens: Vec<Token>,
    position: usize,
}

fn check_css(css: &str) -> Result<(), String> {
    let mut tokenizer = Tokenizer::new(css);
    let tokens: Vec<Token> = std::iter::from_fn(|| tokenizer.next_token()).collect();
    if let Some(token) = tokens
        .iter()
        .find(|token| token.kind == TokenKind::Unsupported)
    {
        return Err(format!("`{}` has no meaning in a css selector", token.text));
    }
    let mut parser = CssParser {
        tokens,
        position: 0,
    };
    let selectors = parser.arguments()?;
    if parser.peek().is_some() {
        return Err(parser.unexpected());
    }
    if selectors.contains(&Argument::Value) {
        return Err("a string or a number is not a css selector".to_owned());
    }
    Ok(())
}

impl CssParser {
    fn peek(&self) -> Option<&TokenKind> {
        self.tokens.get(self.position).map(|token| &token.kind)
    }

    fn eat(&mut self, expected: &TokenKind) -> bool {
        let is_next = self.peek() == Some(expected);
        self.position += usize::from(is_next);
        is_next
    }

    fn unexpected(&self) -> String {
        match self.tokens.get(self.position) {
            Some(token) => format!("unexpected `{}` in a css selector", token.text),
            None => "a css selector ends where more was expected".to_owned(),
        }
    }

    fn skip_whitespace(&mut self) {
        while self.eat(&TokenKind::Whitespace) {}
    }

    fn at_combinator(&self) -> bool {
        matches!(self.peek(), Some(TokenKind::Delim('>' | '+' | '~')))
    }

    /// whether what is next ends a compound selector, as `a.b:hover` is one
    fn at_compound_end(&self) -> bool {
        self.at_combinator()
            || matches!(
                self.peek(),
                None | Some(TokenKind::Comma | TokenKind::CloseParen | TokenKind::Whitespace)
            )
    }

    fn arguments(&mut self) -> Result<Vec<Argument>, String> {
        let mut arguments = vec![self.argument()?];
        loop {
            self.skip_whitespace();
            if !self.eat(&TokenKind::Comma) {
                return Ok(arguments);
            }
            arguments.push(self.argument()?);
        }
    }

    fn argument(&mut self) -> Result<Argument, String> {
        self.skip_whitespace();
        if self.eat(&TokenKind::Number) || self.eat(&TokenKind::String) {
            return Ok(Argument::Value);
        }
        // a selector that starts with a combinator is relative to what it is used on
        if !self.at_combinator() {
            self.compound()?;
        }
        loop {
            self.skip_whitespace();
            if self.at_combinator() {
                self.position += 1;
                self.skip_whitespace();
            } else if self.at_compound_end() {
                return Ok(Argument::Selector);
            }
            self.compound()?;
        }
    }

    fn compound(&mut self) -> Result<(), String> {
        if self.at_compound_end() {
            return Err(self.unexpected());
        }
        while !self.at_compound_end() {
            match self.peek() {
                Some(TokenKind::Ident(_) | TokenKind::Hash | TokenKind::Delim('*')) => {
                    self.position += 1;
                }
                Some(TokenKind::Delim('.')) => {
                    self.position += 1;
                    if !matches!(self.peek(), Some(TokenKind::Ident(_))) {
                        return Err(self.unexpected());
                    }
                    self.position += 1;
                }
                Some(TokenKind::Colon) => {
                    self.position += 1;
                    self.pseudo_class()?;
                }
                Some(TokenKind::OpenSquare) => {
                    while !matches!(self.peek(), None | Some(TokenKind::CloseSquare)) {
                        self.position += 1;
                    }
                    if !self.eat(&TokenKind::CloseSquare) {
                        return Err("a `[` in a css selector is never closed".to_owned());
                    }
                }
                _ => return Err(self.unexpected()),
            }
        }
        Ok(())
    }

    /// a pseudo-class whose `:` is read
    fn pseudo_class(&mut self) -> Result<(), String> {
        let name = match self.peek() {
            Some(TokenKind::Ident(_)) => {
                self.position += 1;
                return Ok(());
            }
            Some(TokenKind::Function(name)) => name.clone(),
            _ => return Err(self.unexpected()),
        };
        self.position += 1;
        if PLAYWRIGHT_PSEUDO_CLASSES.contains(&name.as_str()) {
            self.arguments()?;
        } else {
            self.skip_arguments();
        }
        self.skip_whitespace();
        if self.eat(&TokenKind::CloseParen) {
            Ok(())
        } else {
            Err(self.unexpected())
        }
    }

    /// goes on to the `)` that closes the arguments of a pseudo-class css itself defines
    fn skip_arguments(&mut self) {
        let mut open = 1;
        while let Some(kind) = self.peek() {
            match kind {
                TokenKind::OpenParen | TokenKind::Function(_) => open += 1,
                TokenKind::CloseParen => open -= 1,
                _ => {}
            }
            if open == 0 {
                return;
            }
            self.position += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::selector_error;

    /// each selector and whether playwright 1.66's own `parseSelector` takes it
    #[test]
    fn what_playwright_refuses_is_refused() {
        let cases = include_str!("selector_cases.txt");
        let mut wrong = Vec::new();
        for line in cases.lines().filter(|line| !line.starts_with('#')) {
            let Some((verdict, selector)) = line.split_once('\t') else {
                panic!("a case is a verdict, a tab and a json string: {line}");
            };
            let selector: String = serde_json::from_str(selector).expect("a json string");
            let error = selector_error(&selector, true);
            if error.is_none() != (verdict == "ok") {
                wrong.push(format!("{verdict} {selector:?}: {error:?}"));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn an_error_says_what_is_wrong() {
        let error = |selector| selector_error(selector, true).unwrap_or_default();
        assert_eq!(
            error("div >> >> a"),
            "a css selector ends where more was expected"
        );
        assert_eq!(error("[name=x"), "a `[` in a css selector is never closed");
        assert_eq!(error("a)"), "unexpected `)` in a css selector");
        assert_eq!(error("a { b"), "`{` has no meaning in a css selector");
        assert_eq!(
            error("near=\"a\""),
            "`near=` can't be the first part of a selector"
        );
        assert_eq!(selector_error("internal:and=\"a\"", false), None);
    }
}
