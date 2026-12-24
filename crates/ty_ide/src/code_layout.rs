//! lays the code of a type or a signature out over lines a reader can take in
//!
//! a displayed type is written on one line, whatever its length. here a line wider than
//! [`WIDTH`] is broken at its brackets, as the formatter breaks one: what is between them goes
//! on a line of its own, or one element to a line where that is still too wide
//!
//! ```python
//! def contextmanager[**P, T](
//!     func: (**P) -> Iterator[T]
//! ) -> ((**P) -> _GeneratorContextManager[T, None, None])
//! ```
//!
//! the code is read as tokens, so a bracket or a comma inside a string is never one to break
//! at, and only whitespace next to a bracket or a separator is changed. this is for code as the
//! checker displays it, where an apostrophe either is a quote or, after a name, starts the name's
//! scope, as in `T'return`; see [`apostrophes`]

use std::borrow::Cow;

use ruff_python_ast::token::TokenKind;
use ruff_python_parser::{Mode, ParseOptions, parse_unchecked};
use ruff_text_size::{Ranged, TextRange, TextSize};
use unicode_width::UnicodeWidthStr;

/// the widest a line is left, the formatter's own default
const WIDTH: usize = 88;

const INDENT: usize = 4;

/// `code` with every line wider than [`WIDTH`] broken at its brackets where it has any
///
/// brackets already broken over lines stay broken. code that cannot be taken apart and put
/// together again, because its brackets do not pair up or a comment runs to the end of a line,
/// is given back as it is
pub(crate) fn lay_out_code(code: &str) -> String {
    lay_out_code_after("", code)
}

/// `prefix` and then `code`, as [`lay_out_code`] lays it out with `prefix` on its first line
pub(crate) fn lay_out_code_after(prefix: &str, code: &str) -> String {
    let unchanged = || format!("{prefix}{code}");
    if unchanged().lines().all(|line| line.width() <= WIDTH) {
        return unchanged();
    }
    let Some(lines) = parse(code) else {
        return unchanged();
    };
    let mut writer = Writer::default();
    writer.push(prefix);
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            writer.new_line(0);
        }
        writer.write(line, 0, 0);
    }
    writer.output
}

/// a stretch of code with no bracket or separator to break at, or a bracketed group
enum Piece<'a> {
    Text(&'a str),
    Group(Group<'a>),
}

impl Piece<'_> {
    fn width(&self) -> usize {
        match self {
            Self::Text(text) => text.width(),
            Self::Group(group) => group.width,
        }
    }

    fn is_broken(&self) -> bool {
        matches!(self, Self::Group(group) if group.broken)
    }
}

/// what is between a pair of brackets, brackets included
struct Group<'a> {
    open: &'a str,
    close: &'a str,
    elements: Vec<Element<'a>>,
    /// the width of the group written on one line
    width: usize,
    /// whether the group, or one inside it, is over several lines already
    broken: bool,
}

struct Element<'a> {
    pieces: Vec<Piece<'a>>,
    /// the `,` or `;` after the element, or nothing after the last
    separator: &'a str,
}

impl Element<'_> {
    fn width(&self) -> usize {
        self.pieces.iter().map(Piece::width).sum::<usize>() + self.separator.width()
    }
}

/// a bracket that is open while the code after it is read
struct Open<'a> {
    bracket: &'a str,
    broken: bool,
    elements: Vec<Element<'a>>,
    /// the pieces before the bracket, which the group is added to once it is closed
    before: Vec<Piece<'a>>,
}

/// takes `code` apart into its lines, each with the groups on it
fn parse(code: &str) -> Option<Vec<Vec<Piece<'_>>>> {
    let parsed = parse_unchecked(
        &with_scopes_as_names(code)?,
        ParseOptions::from(Mode::Module).with_basedpython(true),
    );

    let mut lines = Vec::new();
    let mut open: Vec<Open> = Vec::new();
    let mut pieces: Vec<Piece> = Vec::new();
    // where the text not yet in a piece starts
    let mut start = TextSize::default();
    let mut interpolated_strings = 0_usize;

    for token in parsed.tokens() {
        let range = token.range();
        match token.kind() {
            TokenKind::FStringStart | TokenKind::TStringStart => interpolated_strings += 1,
            TokenKind::FStringEnd | TokenKind::TStringEnd => {
                interpolated_strings = interpolated_strings.checked_sub(1)?;
            }
            // a comment ends with its line, and what the lexer cannot read may be anything
            TokenKind::Comment | TokenKind::Unknown => return None,
            _ if interpolated_strings > 0 => {}
            TokenKind::Lpar | TokenKind::Lsqb | TokenKind::Lbrace => {
                push_text(&mut pieces, &code[TextRange::new(start, range.start())]);
                open.push(Open {
                    bracket: &code[range],
                    broken: code[range.end().to_usize()..]
                        .trim_start_matches(' ')
                        .starts_with('\n'),
                    elements: Vec::new(),
                    before: std::mem::take(&mut pieces),
                });
                start = range.end();
            }
            TokenKind::Comma | TokenKind::Semi if let Some(open) = open.last_mut() => {
                push_text(&mut pieces, &code[TextRange::new(start, range.start())]);
                open.elements.push(Element {
                    pieces: trimmed(std::mem::take(&mut pieces)),
                    separator: &code[range],
                });
                start = range.end();
            }
            TokenKind::Rpar | TokenKind::Rsqb | TokenKind::Rbrace => {
                push_text(&mut pieces, &code[TextRange::new(start, range.start())]);
                let Open {
                    bracket,
                    broken,
                    mut elements,
                    before,
                } = open.pop()?;
                let close = &code[range];
                if !matches!((bracket, close), ("(", ")") | ("[", "]") | ("{", "}")) {
                    return None;
                }
                let last = trimmed(std::mem::replace(&mut pieces, before));
                if !last.is_empty() {
                    elements.push(Element {
                        pieces: last,
                        separator: "",
                    });
                }
                let width = bracket.width()
                    + close.width()
                    + elements.iter().map(Element::width).sum::<usize>()
                    + elements.len().saturating_sub(1);
                let broken = broken
                    || elements
                        .iter()
                        .any(|element| element.pieces.iter().any(Piece::is_broken));
                pieces.push(Piece::Group(Group {
                    open: bracket,
                    close,
                    elements,
                    width,
                    broken,
                }));
                start = range.end();
            }
            TokenKind::Newline | TokenKind::NonLogicalNewline
                if open.is_empty() && !range.is_empty() =>
            {
                push_text(&mut pieces, &code[TextRange::new(start, range.start())]);
                lines.push(std::mem::take(&mut pieces));
                start = range.end();
            }
            _ => {}
        }
    }

    if !open.is_empty() {
        return None;
    }
    push_text(&mut pieces, &code[start.to_usize()..]);
    if !pieces.is_empty() {
        lines.push(pieces);
    }
    // a line break inside an element or a string has no place on a line laid out here
    let has_line_break = |pieces: &[Piece]| {
        pieces
            .iter()
            .any(|piece| matches!(piece, Piece::Text(text) if text.contains('\n')))
    };
    let mut remaining: Vec<&[Piece]> = lines.iter().map(Vec::as_slice).collect();
    while let Some(pieces) = remaining.pop() {
        if has_line_break(pieces) {
            return None;
        }
        for piece in pieces {
            if let Piece::Group(group) = piece {
                remaining.extend(
                    group
                        .elements
                        .iter()
                        .map(|element| element.pieces.as_slice()),
                );
            }
        }
    }
    Some(lines)
}

/// what an apostrophe outside a string is in code the checker displays
#[derive(PartialEq, Eq)]
enum Apostrophe {
    /// the start of a name's scope, as in `T'return`
    Scope,
    /// the first quote of a string that nothing closes
    Unclosed,
    /// the first quote of a form such as `<special-form 'Literal['"']'>`, whose end cannot be told
    /// because what is in it is not escaped
    Nested,
}

/// each apostrophe of `code` that is not one of a string's two quotes or inside a string, with
/// where it is. a double quote that nothing closes counts as well
///
/// a string is displayed in single quotes only where it has a double quote in it and no single
/// one, and `b` is the only prefix before one. an apostrophe after any other name starts a scope,
/// and so does one between a type parameter named `b` and `return`, the only scope there is
fn apostrophes(code: &str) -> Vec<(usize, Apostrophe)> {
    let mut found = Vec::new();
    // where the string being read starts, and its quote
    let mut string: Option<(usize, char)> = None;
    let mut name_start = None;
    let mut characters = code.char_indices();
    while let Some((index, character)) = characters.next() {
        if let Some((_, quote)) = string {
            if character == '\\' {
                characters.next();
            } else if character == quote {
                string = None;
            }
            continue;
        }
        if character == '_' || character.is_alphanumeric() {
            name_start.get_or_insert(index);
            continue;
        }
        let name = name_start.take().map(|start| &code[start..index]);
        match character {
            '\'' if name.is_some_and(|name| name != "b" || starts_scope(&code[index + 1..])) => {
                found.push((index, Apostrophe::Scope));
            }
            '\'' if name.is_none()
                && opens_form(&code[..index])
                && !ends_at_next_apostrophe(&code[index + 1..]) =>
            {
                found.push((index, Apostrophe::Nested));
                return found;
            }
            '\'' | '"' => string = Some((index, character)),
            _ => {}
        }
    }
    if let Some((start, _)) = string {
        found.push((start, Apostrophe::Unclosed));
    }
    found
}

fn is_name_character(character: char) -> bool {
    character == '_' || character.is_alphanumeric()
}

/// whether `rest`, the code after an apostrophe, starts with the name of a scope. a type parameter
/// is only ever displayed with the scope `return`
fn starts_scope(rest: &str) -> bool {
    rest.strip_prefix("return")
        .is_some_and(|rest| !rest.starts_with(is_name_character))
}

/// whether `before`, the code before an apostrophe, ends in what a form that is not code is
/// displayed with, such as `<class ` or `<types.UnionType special-form `
fn opens_form(before: &str) -> bool {
    before.ends_with(' ')
        && before.rsplit_once('<').is_some_and(|(_, words)| {
            words.starts_with(is_name_character)
                && words.chars().all(|character| {
                    is_name_character(character) || matches!(character, ' ' | '.' | '-')
                })
        })
}

/// whether the next apostrophe in `rest`, the code after a form's first quote, is its last one: what
/// is before it is a name, or is whole, with `>` after the apostrophe
fn ends_at_next_apostrophe(rest: &str) -> bool {
    let Some((inside, after)) = rest.split_once('\'') else {
        return false;
    };
    if inside.chars().all(is_name_character) {
        return true;
    }
    let mut depth = 0_i32;
    let mut in_string = false;
    let mut characters = inside.chars();
    while let Some(character) = characters.next() {
        match character {
            '\\' if in_string => {
                characters.next();
            }
            '"' => in_string = !in_string,
            '(' | '[' | '{' if !in_string => depth += 1,
            ')' | ']' | '}' if !in_string => depth -= 1,
            _ => {}
        }
    }
    after.starts_with('>') && depth == 0 && !in_string
}

/// whether every string in `code`, a piece of code as the checker displays it, is closed in it
pub(crate) fn closes_its_strings(code: &str) -> bool {
    apostrophes(code)
        .iter()
        .all(|(_, apostrophe)| *apostrophe == Apostrophe::Scope)
}

/// `code` with the apostrophe before each scope written as `_`, so that `T'return` is a name to
/// the lexer and not a string that nothing closes
///
/// every offset is kept, so what is cut out by a token's range can be cut out of `code`. there is
/// nothing where the strings in `code` cannot be told apart
fn with_scopes_as_names(code: &str) -> Option<Cow<'_, str>> {
    let mut output = Cow::Borrowed(code);
    for (index, apostrophe) in apostrophes(code) {
        match apostrophe {
            Apostrophe::Scope => output.to_mut().replace_range(index..=index, "_"),
            Apostrophe::Unclosed => {}
            Apostrophe::Nested => return None,
        }
    }
    Some(output)
}

/// adds `text` to `pieces`, unless it is empty
fn push_text<'a>(pieces: &mut Vec<Piece<'a>>, text: &'a str) {
    if !text.is_empty() {
        pieces.push(Piece::Text(text));
    }
}

/// an element's pieces without the whitespace around them
fn trimmed(mut pieces: Vec<Piece<'_>>) -> Vec<Piece<'_>> {
    if let Some(Piece::Text(text)) = pieces.first_mut() {
        *text = text.trim_start();
    }
    if let Some(Piece::Text(text)) = pieces.last_mut() {
        *text = text.trim_end();
    }
    pieces.retain(|piece| !matches!(piece, Piece::Text("")));
    pieces
}

#[derive(Default)]
struct Writer {
    output: String,
    column: usize,
}

impl Writer {
    fn push(&mut self, text: &str) {
        self.output.push_str(text);
        self.column += text.width();
    }

    fn new_line(&mut self, indent: usize) {
        self.output.push('\n');
        self.output.extend(std::iter::repeat_n(' ', indent));
        self.column = indent;
    }

    /// writes `pieces` on a line indented by `indent`, with `after` columns of the line taken by
    /// what follows them
    fn write(&mut self, pieces: &[Piece], indent: usize, after: usize) {
        for (index, piece) in pieces.iter().enumerate() {
            match piece {
                Piece::Text(text) => self.push(text),
                Piece::Group(group) => {
                    let after = width_to_next_break(&pieces[index + 1..], after);
                    let fits = self.column + group.width <= WIDTH;
                    // breaking a group that fits only makes room for what follows it, which is
                    // for nothing where that is too wide for a line of its own too
                    let fits_with_rest = fits
                        && (self.column + group.width + after <= WIDTH
                            || indent + group.close.width() + after > WIDTH);
                    // and there is no room to be made where the lines inside start past the end
                    if group.elements.is_empty()
                        || indent + INDENT >= WIDTH
                        || (!group.broken && fits_with_rest)
                    {
                        self.write_on_one_line(group);
                    } else {
                        self.write_broken(group, indent);
                    }
                }
            }
        }
    }

    fn write_broken(&mut self, group: &Group, indent: usize) {
        let inner = indent + INDENT;
        self.push(group.open);
        let on_one_line = !group.broken && inner + group.width - 2 <= WIDTH;
        for (index, element) in group.elements.iter().enumerate() {
            if index > 0 && on_one_line {
                self.push(" ");
            } else {
                self.new_line(inner);
            }
            self.write(&element.pieces, inner, element.separator.width());
            self.push(element.separator);
        }
        self.new_line(indent);
        self.push(group.close);
    }

    fn write_on_one_line(&mut self, group: &Group) {
        self.push(group.open);
        for (index, element) in group.elements.iter().enumerate() {
            if index > 0 {
                self.push(" ");
            }
            for piece in &element.pieces {
                match piece {
                    Piece::Text(text) => self.push(text),
                    Piece::Group(group) => self.write_on_one_line(group),
                }
            }
            self.push(element.separator);
        }
        self.push(group.close);
    }
}

/// the columns taken by what follows a group up to the next place the line can be broken,
/// which is after the next group's opening bracket, or `after` it where there is none
fn width_to_next_break(pieces: &[Piece], after: usize) -> usize {
    let mut width = 0;
    for piece in pieces {
        match piece {
            Piece::Text(text) => width += text.width(),
            Piece::Group(group) if group.elements.is_empty() => width += group.width,
            Piece::Group(group) => return width + group.open.width(),
        }
    }
    width + after
}

#[cfg(test)]
mod tests {
    use super::{
        closes_its_strings, lay_out_code, lay_out_code_after, parse, with_scopes_as_names,
    };
    use insta::assert_snapshot;

    #[test]
    fn code_that_fits_is_left_alone() {
        for code in [
            "int",
            "def f(a: int) -> str",
            "def f(\n    a: int,\n    b: str\n) -> str",
        ] {
            assert_eq!(lay_out_code(code), code);
        }
    }

    /// a type parameter displayed with its scope, whose apostrophe opens no string
    #[test]
    fn scoped_type_parameters() {
        assert_snapshot!(lay_out_code(
            "def retry[Result](function: (**Parameters) -> Awaitable[Result]) -> ((**Parameters'return) -> CoroutineType[Any, Any, Result | RetriesExhausted[Parameters'return]])",
        ), @"
        def retry[Result](function: (**Parameters) -> Awaitable[Result]) -> (
            (**Parameters'return) -> CoroutineType[
                Any, Any, Result | RetriesExhausted[Parameters'return]
            ]
        )
        ");
    }

    /// a type parameter's scope is not a bytes literal where the parameter is named `b`
    #[test]
    fn scoped_type_parameter_named_b() {
        assert_snapshot!(lay_out_code(
            "def dec[b]() -> ((b'return, dict[str, dict[str, b'return]], AnotherRatherLongTypeName, /) -> b'return)",
        ), @"
        def dec[b]() -> (
            (b'return, dict[str, dict[str, b'return]], AnotherRatherLongTypeName, /) -> b'return
        )
        ");
        for code in [
            "(b'return) -> int",
            r#"(b'return, Literal["x, y"], int, /) -> b'return"#,
            r#"(x: b'return, y: str = "a", /) -> int"#,
            r#"tuple[b'return, Literal[b'x"y'], b'return]"#,
            r#"tuple[b'return, Literal["' x , y [ z ]", 'q" r-'], b'return]"#,
        ] {
            assert!(closes_its_strings(code), "{code}");
            assert!(
                with_scopes_as_names(code).is_some_and(|code| !code.contains("b'return")),
                "{code}"
            );
        }
        assert!(!closes_its_strings("Literal[b'"));
        assert!(!closes_its_strings(r#"Literal[b'x""#));
    }

    #[test]
    fn overloads_of_a_decorator() {
        assert_snapshot!(lay_out_code(
            "def contextmanager[**Parameters, Element, Raised, MaySuppressed, Suppressed](func: (**Parameters) -> Generator[Element, None, object] raises (Raised | Yield[Suppresses=Suppressed, MaySuppress=MaySuppressed])) -> ((**Parameters) -> _GeneratorContextManager[Element, None, None, Raised, MaySuppressed, Suppressed])
def contextmanager[**Parameters, Element](func: (**Parameters) -> Iterator[Element]) -> ((**Parameters) -> _GeneratorContextManager[Element])",
        ), @"
        def contextmanager[**Parameters, Element, Raised, MaySuppressed, Suppressed](
            func: (**Parameters) -> Generator[Element, None, object] raises (
                Raised | Yield[Suppresses=Suppressed, MaySuppress=MaySuppressed]
            )
        ) -> (
            (**Parameters) -> _GeneratorContextManager[
                Element, None, None, Raised, MaySuppressed, Suppressed
            ]
        )
        def contextmanager[**Parameters, Element](
            func: (**Parameters) -> Iterator[Element]
        ) -> ((**Parameters) -> _GeneratorContextManager[Element])
        ");
    }

    /// a signature the display has put one parameter to a line keeps them so, and a parameter
    /// that is too wide is broken under its own indentation
    #[test]
    fn parameters_already_on_lines() {
        assert_snapshot!(lay_out_code(
            "def f(\n    first: int,\n    second: dict[str, tuple[int, str, bytes]] | list[dict[str, tuple[int, str, bytes]]] | None = None\n) -> str",
        ), @"
        def f(
            first: int,
            second: dict[str, tuple[int, str, bytes]] | list[
                dict[str, tuple[int, str, bytes]]
            ] | None = None
        ) -> str
        ");
    }

    #[test]
    fn brackets_and_commas_in_strings() {
        assert_snapshot!(lay_out_code(
            r#"def f(first: Literal["(", "[,", "a rather long string, with a comma (and a bracket) in it"], second: str) -> None"#,
        ), @r#"
        def f(
            first: Literal[
                "(", "[,", "a rather long string, with a comma (and a bracket) in it"
            ],
            second: str
        ) -> None
        "#);
    }

    #[test]
    fn a_type_with_no_bracket_is_left_alone() {
        let code = ["AVeryLongClassName"; 8].join(" | ");
        assert_eq!(lay_out_code(&code), code);
    }

    #[test]
    fn code_that_cannot_be_taken_apart_is_left_alone() {
        let long = "a".repeat(100);
        for code in [
            format!("f({long}, b"),
            format!("f({long}]"),
            format!("f({long}, # why\n    b)"),
            format!("f('{long})"),
        ] {
            assert!(parse(&code).is_none(), "{code}");
            assert_eq!(lay_out_code(&code), code);
        }
    }

    /// a string with a double quote in it is displayed in single quotes, with or without a prefix
    #[test]
    fn single_quoted_strings() {
        let long = "a".repeat(40);
        for string in [
            format!(r#"b'{long} [ x , y ] ""'"#),
            format!(r#"'{long} ( x , y "'"#),
        ] {
            let laid_out = lay_out_code(&format!("Literal[{string}, {string}] | T'return"));
            assert_eq!(laid_out.matches(&string).count(), 2, "{laid_out}");
            assert!(laid_out.lines().count() > 1, "{laid_out}");
        }
    }

    /// a form in quotes is displayed with the quotes in it as they are. where they leave no way to
    /// tell its end the code is left alone, so that no string in it is broken
    #[test]
    fn quoted_forms() {
        let rest = ["SomeRatherLongTypeName"; 4].join(", ");
        for form in [
            r#"<special-form 'Literal['x , y [ z ]"', 'z"']'>"#,
            r#"<special-form 'Literal[b'x , y [ z ]"', b'z"']'>"#,
            r#"<types.UnionType special-form 'int | Literal['x , y [ z ]"']'>"#,
            r#"<special-form 'Literal["]", '> , y"']'>"#,
            r#"<class 'list[Literal["it's , x"]]'>"#,
            r#"<class 'list[Literal["\"]]'>  ,  x"]]'>"#,
        ] {
            let code = format!("tuple[{form}, {rest}]");
            assert_eq!(lay_out_code(&code), code);
        }
        for form in [
            r#"<class 'list[Literal["a , b", "["]]'>"#,
            "<special-form 'dict[str, int]'>",
        ] {
            let laid_out = lay_out_code(&format!("tuple[{form}, {rest}]"));
            assert!(laid_out.contains(form), "{laid_out}");
            assert!(laid_out.lines().count() > 1, "{laid_out}");
        }
        // the names of a protocol's members are strings of their own
        let code = format!("tuple[<Protocol with members 'first', 'second'>, {rest}]");
        let laid_out = lay_out_code(&code);
        assert!(laid_out.lines().count() > 1, "{laid_out}");
        assert!(
            laid_out.split_whitespace().eq(code
                .replace('[', "[ ")
                .replace(']', " ]")
                .split_whitespace())
        );
    }

    /// what is before the code takes up its first line, and is not broken itself
    #[test]
    fn code_after_a_prefix() {
        let prefix = "(key of AVeryLongTypedDictNameForTheOwnerOfTheKeys) a_rather_long_key_name: ";
        assert_snapshot!(lay_out_code_after(prefix, "dict[str, int]"), @"
        (key of AVeryLongTypedDictNameForTheOwnerOfTheKeys) a_rather_long_key_name: dict[
            str, int
        ]
        ");
    }

    /// what follows a group is too wide for a line whether or not the group is broken
    #[test]
    fn a_group_is_not_broken_for_nothing() {
        let rest = ["AVeryLongClassName"; 8].join(" | ");
        let code = format!("int & Top[(...) -> object] & {rest}");
        assert_eq!(lay_out_code(&code), code);
    }

    /// the lines of a type nested deeper than a line is wide do not go on getting longer
    #[test]
    fn deep_nesting() {
        let code = format!("{}int{}", "list[".repeat(200), "]".repeat(200));
        let laid_out = lay_out_code(&code);
        assert!(laid_out.len() < 10 * code.len(), "{}", laid_out.len());
    }

    /// laying code out moves whitespace and nothing else
    #[test]
    fn only_whitespace_changes() {
        let long = "SomeRatherLongTypeName";
        for code in [
            format!("<class 'dict[{long}, list[{long}], tuple[{long}, {long}, {long}, {long}]]'>"),
            format!("({long}, {long}, {long}, {long}, {long},) -> {long}"),
            format!("def f({long}: () -> {long}, {long}: {long} = {{}}) -> {long}[{long}, {long}]"),
            format!("protocol({long}: int; def {long}(self) -> str; def {long}(self) -> str)"),
        ] {
            let laid_out = lay_out_code(&code);
            assert_eq!(
                laid_out.split_whitespace().collect::<String>(),
                code.split_whitespace().collect::<String>()
            );
        }
    }
}
