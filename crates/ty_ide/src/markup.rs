use std::fmt;
use std::fmt::Formatter;

use crate::code_layout::{closes_its_strings, lay_out_code};

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum MarkupKind {
    PlainText,
    Markdown,
}

impl MarkupKind {
    pub(crate) const fn fenced_code_block<T>(
        self,
        code: T,
        language: &str,
    ) -> FencedCodeBlock<'_, T>
    where
        T: fmt::Display,
    {
        FencedCodeBlock {
            language,
            code,
            kind: self,
        }
    }

    pub(crate) const fn horizontal_line(self) -> HorizontalLine {
        HorizontalLine { kind: self }
    }
}

pub(crate) struct FencedCodeBlock<'a, T> {
    language: &'a str,
    code: T,
    kind: MarkupKind,
}

impl<T> fmt::Display for FencedCodeBlock<'_, T>
where
    T: fmt::Display,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind {
            MarkupKind::PlainText => self.code.fmt(f),
            MarkupKind::Markdown => {
                let code = self.code.to_string();
                // Type names can contain arbitrary text, including Markdown fences.
                // Inspect the complete rendered value so a fence cannot span display writes.
                let longest_backticks = code
                    .split(|character| character != '`')
                    .map(str::len)
                    .max()
                    .unwrap_or(0);
                let fence = "`".repeat(longest_backticks.max(2) + 1);
                write!(f, "{fence}{}\n{code}\n{fence}", self.language)
            }
        }
    }
}

#[derive(Debug, Copy, Clone)]
pub(crate) struct HorizontalLine {
    kind: MarkupKind,
}

impl fmt::Display for HorizontalLine {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self.kind {
            MarkupKind::PlainText => {
                f.write_str("\n---------------------------------------------\n")
            }
            MarkupKind::Markdown => {
                write!(f, "\n---\n")
            }
        }
    }
}

/// `code` as a markdown block of its own, laid out over lines by `lay_out_code`
pub fn code_block_markdown(code: &str) -> String {
    MarkupKind::Markdown
        .fenced_code_block(lay_out_code(code), "python")
        .to_string()
}

/// a diagnostic's message as markdown that reads as the message does: its code spans are code,
/// its lines are lines, and nothing else in it is markup
pub fn message_markdown(message: &str) -> String {
    message
        .lines()
        .map(message_line_markdown)
        .collect::<Vec<_>>()
        .join("  \n")
}

fn message_line_markdown(line: &str) -> String {
    let mut markdown = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(start) = rest.find('`') {
        escape_into(&mut markdown, &rest[..start]);
        rest = &rest[start..];
        let content = rest.trim_start_matches('`');
        let ticks = rest.len() - content.len();
        if let Some(code) = span_content(content, ticks) {
            push_code_span(&mut markdown, code);
            rest = &content[code.len() + ticks..];
        } else {
            escape_into(&mut markdown, &rest[..ticks]);
            rest = content;
        }
    }
    escape_into(&mut markdown, rest);
    markdown
}

/// the code of the span that a run of `ticks` backticks before `text` opens, or nothing where no
/// run of that length closes it
///
/// a message does not escape a backtick in the code it quotes, as in `` `Literal["`"]` ``, so a
/// run that would leave a string open is passed over where a later one does not
fn span_content(text: &str, ticks: usize) -> Option<&str> {
    let mut first = None;
    let mut index = 0;
    while let Some(start) = text[index..].find('`').map(|start| index + start) {
        let run = text[start..].len() - text[start..].trim_start_matches('`').len();
        if run == ticks {
            let code = &text[..start];
            if closes_its_strings(code) {
                return Some(code);
            }
            first = first.or(Some(code));
        }
        index = start + run;
    }
    first
}

/// adds `code` to `markdown` as a span, between more backticks than there are in a row in it
fn push_code_span(markdown: &mut String, code: &str) {
    let longest = code
        .split(|character| character != '`')
        .map(str::len)
        .max()
        .unwrap_or_default();
    let ticks = "`".repeat(longest + 1);
    // a space at each end is not part of the code, and keeps its backticks apart from the span's
    let padding = if code.starts_with('`') || code.ends_with('`') {
        " "
    } else {
        ""
    };
    markdown.extend([ticks.as_str(), padding, code, padding, ticks.as_str()]);
}

/// adds `text` to `markdown`, escaping each character markdown could read as markup, and keeping
/// the spaces it would drop: those a line starts with, and all but the first of several
fn escape_into(markdown: &mut String, text: &str) {
    for character in text.chars() {
        if character == ' '
            && (markdown.is_empty() || markdown.ends_with(' ') || markdown.ends_with("&nbsp;"))
        {
            markdown.push_str("&nbsp;");
            continue;
        }
        // `1.` and `1)` start a list only where nothing but the number is before them
        let ends_list_number = matches!(character, '.' | ')')
            && !markdown.trim_start().is_empty()
            && markdown
                .trim_start()
                .bytes()
                .all(|byte| byte.is_ascii_digit());
        if ends_list_number
            || matches!(
                character,
                '\\' | '`'
                    | '*'
                    | '_'
                    | '['
                    | ']'
                    | '<'
                    | '>'
                    | '#'
                    | '&'
                    | '~'
                    | '|'
                    | '-'
                    | '+'
                    | '='
            )
        {
            markdown.push('\\');
        }
        markdown.push(character);
    }
}

#[cfg(test)]
mod tests {
    use super::{MarkupKind, message_markdown};

    #[test]
    fn message_as_markdown() {
        for (message, markdown) in [
            (
                "Object of type `<class 'int'>` is not *callable*",
                r"Object of type `<class 'int'>` is not \*callable\*",
            ),
            (
                r#"found `Literal["`x"]` and `Literal["y`z"]`"#,
                r#"found ``Literal["`x"]`` and ``Literal["y`z"]``"#,
            ),
            (
                r#"expected `Literal['"', "z"]`, found `Literal['q"']`"#,
                r#"expected `Literal['"', "z"]`, found `Literal['q"']`"#,
            ),
            (
                "    └── a\n\ninfo:   b",
                "&nbsp;&nbsp;&nbsp;&nbsp;└── a  \n  \ninfo: &nbsp;&nbsp;b",
            ),
            ("a <b> ``c`d`` __e__", r"a \<b\> ``c`d`` \_\_e\_\_"),
            ("an unpaired ` backtick", r"an unpaired \` backtick"),
            ("1. first\n- second", "1\\. first  \n\\- second"),
            ("version 3.13 (or later)", "version 3.13 (or later)"),
        ] {
            assert_eq!(message_markdown(message), markdown);
        }
    }

    #[test]
    fn ordinary_code_fence() {
        assert_eq!(
            MarkupKind::Markdown
                .fenced_code_block("int", "python")
                .to_string(),
            "```python\nint\n```"
        );
    }

    #[test]
    fn embedded_code_fences() {
        for length in [3, 4, 7] {
            let embedded = "`".repeat(length);
            let code = format!("name\n{embedded}\n![image](https://example.invalid/)\n{embedded}");
            let fence = "`".repeat(length + 1);
            assert_eq!(
                MarkupKind::Markdown
                    .fenced_code_block(&code, "python")
                    .to_string(),
                format!("{fence}python\n{code}\n{fence}")
            );
            assert_eq!(
                MarkupKind::PlainText
                    .fenced_code_block(&code, "python")
                    .to_string(),
                code
            );
        }
    }

    #[test]
    fn fence_spanning_formatted_values() {
        let code = std::fmt::from_fn(|f| {
            f.write_str("``")?;
            f.write_str("```")
        });

        assert_eq!(
            MarkupKind::Markdown
                .fenced_code_block(code, "python")
                .to_string(),
            "``````python\n`````\n``````"
        );
    }
}
