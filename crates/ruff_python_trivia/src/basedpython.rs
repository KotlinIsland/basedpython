//! basedpython-specific trivia analysis.

use ruff_source_file::find_newline;
use ruff_text_size::{TextLen, TextRange, TextSize};

/// How a triple-quoted basedpython string's body is auto-dedented.
///
/// See [`dedent_triple_quoted_body`].
#[derive(Debug, PartialEq, Eq)]
pub enum TripleQuotedDedent<'a> {
    /// The body is left exactly as written, either because it does not have the
    /// shape a dedent applies to or because its lines share no indentation.
    Unchanged,

    /// The body's lines of text all start with `indent`, which is stripped from
    /// each of them.
    Dedents {
        indent: &'a str,
        /// the runs of the body the dedent keeps, as ranges of the body in order
        ///
        /// the text the string holds is these runs read one after another: each line
        /// of text after the indent the lines share, with the line ending that ends it,
        /// except that a blank line keeps only its line ending, the opening line ending
        /// is dropped, and so is the line the closing quotes sit on together with the
        /// line ending before it. a line that starts inside a replacement field is kept
        /// whole, in the run of the line before it, so the code of a replacement field
        /// is never split between runs. a run is never empty. what is dropped is
        /// whitespace and nothing else, so an escape sequence never straddles two runs,
        /// save for a `\` ending the last line, whose line ending is dropped: a reader of
        /// the string rejects that one (`ruff_python_ast::str::dedent`)
        runs: Vec<TextRange>,
    },

    /// The closing quotes are indented past the content, so there is no
    /// consistent depth to dedent to.
    ClosingOverIndented,
}

/// Analyse the body of a triple-quoted string — the text between the quotes —
/// for basedpython's [auto-dedent](https://docs.basedpython.org/features/dedent-strings).
///
/// A body is dedented when it opens on the line after the quotes and the closing
/// quotes sit on a line of their own: together those make the closing line's
/// indentation the depth the content is written at.
///
/// `fields` are the replacement fields of an f- or t-string, braces included, as
/// ranges of the body. a line that starts inside one continues the field's code,
/// a string nested in it included, rather than starting a line of the string's
/// text: it is no part of the indent the lines share, and nothing is stripped
/// from it. a line ends at `\n`, `\r\n` or a lone `\r`, as python reads source
pub fn dedent_triple_quoted_body<'a>(
    body: &'a str,
    fields: &[TextRange],
) -> TripleQuotedDedent<'a> {
    let lines = body_lines(body);
    // the body opens with a line ending and closes on the line the closing quotes sit on
    let [opening, content @ .., closing] = lines.as_slice() else {
        return TripleQuotedDedent::Unchanged;
    };
    if !opening.text.is_empty() || content.is_empty() {
        return TripleQuotedDedent::Unchanged;
    }
    // a closing line that started inside a field would hold the brace closing it, so a
    // closing line of whitespace alone is a line of the string's text
    let closing_indent = &body[closing.text];
    if !closing_indent.chars().all(|c| c == ' ' || c == '\t') {
        return TripleQuotedDedent::Unchanged;
    }

    let starts_text = |line: &BodyLine| line.starts_text(fields);
    let is_blank = |line: &BodyLine| body[line.text].trim().is_empty();
    let text_lines = || {
        content
            .iter()
            .filter(|line| starts_text(line) && !is_blank(line))
            .map(|line| &body[line.text])
    };
    let indent = text_lines()
        .map(leading_whitespace)
        .reduce(common_prefix)
        .unwrap_or_default();

    // a closing quote indented past the actual content of the string has no
    // consistent dedent interpretation — the caller refuses rather than silently
    // producing a misaligned literal
    if text_lines().next().is_some() && closing_indent.len() > indent.len() {
        return TripleQuotedDedent::ClosingOverIndented;
    }

    if indent.is_empty() {
        return TripleQuotedDedent::Unchanged;
    }

    let mut runs: Vec<TextRange> = Vec::new();
    for (index, line) in content.iter().enumerate() {
        let start = if !starts_text(line) {
            line.text.start()
        } else if is_blank(line) {
            // a blank line is erased entirely; what is left of it is the line ending
            line.text.end()
        } else {
            line.text.start() + indent.text_len()
        };
        // the last line's ending is the one before the closing line, which is dropped
        let end = if index + 1 < content.len() {
            line.full_end
        } else {
            line.text.end()
        };
        if start < end {
            // a line that starts inside a field joins the run of the line before it, which
            // holds the rest of the field, so the code of a field is never split between runs
            match runs.last_mut() {
                Some(last) if last.end() == start && !starts_text(line) => {
                    *last = TextRange::new(last.start(), end);
                }
                _ => runs.push(TextRange::new(start, end)),
            }
        }
    }
    TripleQuotedDedent::Dedents { indent, runs }
}

/// a line of the body of a triple-quoted string
pub struct BodyLine {
    /// the line, without the line ending after it
    pub text: TextRange,
    /// where the line ending after it ends, which is the end of the body for the last line
    full_end: TextSize,
}

impl BodyLine {
    /// whether the line starts a line of the string's text, rather than continuing the code of
    /// one of its replacement fields, whose ranges of the body, braces included, are `fields`
    pub fn starts_text(&self, fields: &[TextRange]) -> bool {
        let start = self.text.start();
        !fields
            .iter()
            .any(|field| field.start() < start && start < field.end())
    }
}

/// the lines of `body`, the text between the quotes of a triple-quoted string, the last one
/// being whatever follows its last line ending, even when that is nothing
pub fn body_lines(body: &str) -> Vec<BodyLine> {
    let mut lines = Vec::new();
    let mut start = TextSize::default();
    while let Some((index, ending)) = find_newline(&body[start.to_usize()..]) {
        let end = start + body[start.to_usize()..][..index].text_len();
        let full_end = end + ending.text_len();
        lines.push(BodyLine {
            text: TextRange::new(start, end),
            full_end,
        });
        start = full_end;
    }
    lines.push(BodyLine {
        text: TextRange::new(start, body.text_len()),
        full_end: body.text_len(),
    });
    lines
}

fn leading_whitespace(line: &str) -> &str {
    let end = line
        .find(|c: char| c != ' ' && c != '\t')
        .unwrap_or(line.len());
    &line[..end]
}

fn common_prefix<'a>(a: &'a str, b: &'a str) -> &'a str {
    let end = a
        .char_indices()
        .zip(b.chars())
        .find_map(|((index, x), y)| (x != y).then_some(index))
        .unwrap_or(a.len().min(b.len()));
    &a[..end]
}

#[cfg(test)]
mod tests {
    use ruff_text_size::{TextRange, TextSize};

    use super::{TripleQuotedDedent, dedent_triple_quoted_body};

    /// the runs of `body`, whose replacement fields are `fields`, when it is dedented
    fn runs(body: &str, fields: &[TextRange]) -> Option<Vec<TextRange>> {
        match dedent_triple_quoted_body(body, fields) {
            TripleQuotedDedent::Dedents { runs, .. } => Some(runs),
            TripleQuotedDedent::Unchanged | TripleQuotedDedent::ClosingOverIndented => None,
        }
    }

    /// the text `body` holds once it is dedented, read off its runs
    fn dedented(body: &str) -> Option<String> {
        dedented_with_fields(body, &[])
    }

    /// the text `body`, whose replacement fields are the ones written between `{` and the
    /// `}` matching it, holds once it is dedented, fields included
    fn dedented_with_fields(body: &str, fields: &[TextRange]) -> Option<String> {
        let runs = runs(body, fields)?;
        Some(runs.iter().map(|run| &body[*run]).collect())
    }

    /// the range of `field` in `body`, where it is written once
    fn field(body: &str, field: &str) -> TextRange {
        let start = body.find(field).expect("the field is in the body");
        TextRange::at(
            TextSize::try_from(start).expect("a short body"),
            TextSize::of(field),
        )
    }

    fn indent(body: &str) -> Option<&str> {
        match dedent_triple_quoted_body(body, &[]) {
            TripleQuotedDedent::Dedents { indent, .. } => Some(indent),
            TripleQuotedDedent::Unchanged | TripleQuotedDedent::ClosingOverIndented => None,
        }
    }

    #[test]
    fn runs_hold_each_line_after_the_indent() {
        assert_eq!(
            dedented("\n    a\n      (b\n    ").as_deref(),
            Some("a\n  (b")
        );
    }

    #[test]
    fn runs_keep_only_the_newline_of_a_blank_line() {
        assert_eq!(
            dedented("\n    a\n  \n\n    b\n  ").as_deref(),
            Some("a\n\n\nb")
        );
    }

    #[test]
    fn runs_are_never_empty() {
        let body = "\n    a\n\n    b\n";
        let runs = runs(body, &[]).expect("a dedented body");
        assert!(runs.iter().all(|run| !run.is_empty()), "{runs:?}");
    }

    /// python reads `\r\n` and a lone `\r` as the end of a line, as it does `\n`. the runs
    /// keep each line's own ending
    #[test]
    fn every_line_ending_ends_a_line() {
        assert_eq!(
            dedented("\r\n    a\r\n      b\r\n    ").as_deref(),
            Some("a\r\n  b")
        );
        assert_eq!(
            dedented("\r    a\r      b\r    ").as_deref(),
            Some("a\r  b")
        );
        assert_eq!(
            dedented("\r\n    a\n\r      b\r    ").as_deref(),
            Some("a\n\r  b")
        );
    }

    #[test]
    fn an_undedented_body_has_no_runs() {
        assert_eq!(dedented("\nhello\n"), None);
        assert_eq!(dedented("one line"), None);
        assert_eq!(dedented("\n  asdf\n    "), None);
    }

    /// a line that starts inside a replacement field continues its code, a string nested
    /// in it included: nothing is stripped from it
    #[test]
    fn a_line_starting_inside_a_field_is_kept_whole() {
        let body = "\n    x {'''p\n        q'''} y\n    ";
        let fields = [field(body, "{'''p\n        q'''}")];
        assert_eq!(
            dedented_with_fields(body, &fields).as_deref(),
            Some("x {'''p\n        q'''} y")
        );
        assert_eq!(runs(body, &fields).map(|runs| runs.len()), Some(1));
    }

    /// nor does it count towards the indent the lines of text share, however shallow it is
    #[test]
    fn a_line_starting_inside_a_field_is_no_part_of_the_indent() {
        let body = "\n    a {x\n  .y\n} b\n    c\n    ";
        let fields = [field(body, "{x\n  .y\n}")];
        assert_eq!(
            dedented_with_fields(body, &fields).as_deref(),
            Some("a {x\n  .y\n} b\nc")
        );
        assert_eq!(
            dedent_triple_quoted_body(body, &[]),
            TripleQuotedDedent::ClosingOverIndented
        );
    }

    /// the line a field opens on is a line of text, which the indent is stripped from
    #[test]
    fn a_line_a_field_opens_on_is_dedented() {
        let body = "\n    {x}\n      {y\n}\n    ";
        let fields = [field(body, "{x}"), field(body, "{y\n}")];
        assert_eq!(
            dedented_with_fields(body, &fields).as_deref(),
            Some("{x}\n  {y\n}")
        );
    }

    #[test]
    fn dedents_indented_body() {
        assert_eq!(indent("\n    hello\n    "), Some("    "));
    }

    #[test]
    fn dedents_to_the_shallowest_line() {
        assert_eq!(indent("\n    a\n  b\n"), Some("  "));
    }

    #[test]
    fn blank_lines_do_not_count_towards_the_indent() {
        assert_eq!(indent("\n    a\n\n    b\n    "), Some("    "));
    }

    #[test]
    fn body_opening_on_the_quote_line_is_unchanged() {
        assert_eq!(
            dedent_triple_quoted_body("one line.\n    more\n    ", &[]),
            TripleQuotedDedent::Unchanged
        );
    }

    #[test]
    fn closing_quotes_sharing_a_line_are_unchanged() {
        assert_eq!(
            dedent_triple_quoted_body("\n    a\n    b", &[]),
            TripleQuotedDedent::Unchanged
        );
    }

    #[test]
    fn unindented_body_is_unchanged() {
        assert_eq!(
            dedent_triple_quoted_body("\nhello\n", &[]),
            TripleQuotedDedent::Unchanged
        );
    }

    #[test]
    fn whitespace_only_body_is_unchanged() {
        assert_eq!(
            dedent_triple_quoted_body("\n    ", &[]),
            TripleQuotedDedent::Unchanged
        );
        assert_eq!(
            dedent_triple_quoted_body("\n\n    ", &[]),
            TripleQuotedDedent::Unchanged
        );
    }

    #[test]
    fn closing_quotes_past_the_content() {
        assert_eq!(
            dedent_triple_quoted_body("\n  asdf\n    ", &[]),
            TripleQuotedDedent::ClosingOverIndented
        );
        assert_eq!(
            dedent_triple_quoted_body("\nasdf\n    ", &[]),
            TripleQuotedDedent::ClosingOverIndented
        );
    }
}
