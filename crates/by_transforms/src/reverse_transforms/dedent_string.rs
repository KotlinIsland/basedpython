//! Reverse of `crate::transforms::dedent_string`:
//!   `"""\\\nsome-text\\\n"""` → `"""\n    some-text\n    """`
//!   `"""\\\nsome-text"""`     → `"""\n    some-text\n    """`
//!
//! a string that opens with a line continuation, and whose closing quotes follow either its
//! text or another line continuation, is written as the dedented string that holds the same
//! text: each line of its text is indented by the containing line's indentation plus four
//! spaces. a line that starts inside a replacement field is code, and stays as it is. a string
//! whose lines share an indent of their own, or have a blank line holding whitespace, holds
//! text no dedented string does, and is left as it is
//!
//! a string written the way a dedented string is, which python does not dedent, would hold
//! other text in basedpython, so it is written as one that is not:
//!   `"""\n    some-text\n    """` → `"""\\n\\\n    some-text\n    """`
//! or, in a replacement field, which python 3.11 allows no backslash in, as
//!   `"""\n    some-text\n    """ ""`
//!
//! the text of a `=` field is the source between its braces, so one that holds such a string is
//! taken apart, as the forward direction takes apart one whose expression it lowers. nothing
//! keeps the text a t-string's field reports, so a t-string that holds one is refused
//!
//! a docstring is left as it is, for its readers to strip the indent from

use ruff_diagnostics::{Edit, Fix};
use ruff_python_ast::helpers::is_docstring_stmt;
use ruff_python_ast::str::{Dedent, dedent};
use ruff_python_ast::str_prefix::AnyStringPrefix;
use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{AnyStringFlags, Expr, InterpolatedStringElements, Stmt, StringFlags};
use ruff_python_trivia::basedpython::body_lines;
use ruff_source_file::{LineRanges, find_newline};
use ruff_text_size::{Ranged, TextLen, TextRange, TextSize};

use crate::transforms::debug_field::{rewrites_expression, take_apart};
use crate::transforms::template_expression::read_expressions;

pub(crate) struct IndentString<'src> {
    source: &'src str,
    /// the docstrings of the statements visited so far
    docstrings: Vec<TextRange>,
    /// how many f- and t-strings the expression being visited stands in a replacement field of
    fields: usize,
    pub(crate) edits: Vec<Fix>,
    /// the edits without which a string would hold other text in basedpython
    undedented: Vec<Fix>,
}

impl<'src> IndentString<'src> {
    pub(crate) fn new(source: &'src str, suite: &[Stmt]) -> Self {
        let mut this = Self {
            source,
            docstrings: Vec::new(),
            fields: 0,
            edits: Vec::new(),
            undedented: Vec::new(),
        };
        this.note_docstring(suite);
        this
    }

    fn note_docstring(&mut self, body: &[Stmt]) {
        if let Some(first) = body.first()
            && is_docstring_stmt(first)
        {
            self.docstrings.push(first.range());
        }
    }

    /// `string`, whose replacement fields are `fields`, braces included
    fn check(&mut self, string: TextRange, flags: AnyStringFlags, fields: &[TextRange]) {
        if !flags.is_triple_quoted() || flags.is_unclosed() || flags.is_byte_string() {
            return;
        }
        let body = TextRange::new(
            string.start() + flags.opener_len(),
            string.end() - flags.closer_len(),
        );
        if !flags.prefix().is_raw() && self.indent(string, body, fields) {
            return;
        }
        match dedent(self.source, string, flags, fields) {
            Dedent::Unchanged => {}
            Dedent::Runs { .. } if self.docstrings.contains(&string) => {}
            Dedent::Runs { .. } | Dedent::Invalid(_) => self.keep_undedented(string, body, flags),
        }
    }

    /// write the string whose body is `body` as the dedented string holding the same text, if
    /// it is written as one would be in python and there is one
    fn indent(&mut self, string: TextRange, body: TextRange, fields: &[TextRange]) -> bool {
        let text = &self.source[body];
        let Some((0, opening)) = text.strip_prefix('\\').and_then(find_newline) else {
            return false;
        };
        let start = '\\'.text_len() + opening.text_len();
        // the line continuation the text ends in, unless the closing quotes follow the text.
        // a `\\` is one only when it is not the second half of an escaped backslash
        let last = text.trim_end_matches(['\n', '\r']);
        let continues = (last.len() - last.trim_end_matches('\\').len()) % 2 == 1;
        let end = match &text.as_bytes()[last.len()..] {
            [] => text.text_len(),
            b"\n" | b"\r" | b"\r\n" if continues => last.text_len() - '\\'.text_len(),
            _ => return false,
        };
        // the closing quotes of `"""\\\n"""` follow the opening line continuation
        if end < start {
            return false;
        }
        // a `\r` is a line ending of its own, unless what follows it is a `\n`
        let closing = if end < text.text_len() {
            &text[last.len()..]
        } else {
            opening.as_str()
        };
        if text[..end.to_usize()].ends_with('\r') && closing.starts_with('\n') {
            return false;
        }
        let content = TextRange::new(start, end) + body.start();
        let fields: Vec<TextRange> = fields
            .iter()
            .filter(|field| content.contains_range(**field))
            .map(|field| *field - content.start())
            .collect();
        let mut lines = Vec::new();
        for line in body_lines(&self.source[content]) {
            if !line.starts_text(&fields) {
                continue;
            }
            let text = &self.source[line.text + content.start()];
            if text.is_empty() {
                continue;
            }
            // a dedented string holds nothing of a blank line but its line ending
            if text.trim().is_empty() {
                return false;
            }
            lines.push(line.text.start() + content.start());
        }
        // an indent the lines share is stripped with the one they are given
        let mut starts = lines
            .iter()
            .map(|line| self.source[usize::from(*line)..].chars().next());
        let Some(first) = starts.next() else {
            return false;
        };
        if matches!(first, Some(' ' | '\t')) && starts.all(|start| start == first) {
            return false;
        }

        let indent = format!("{}    ", self.line_indent(string.start()));
        self.delete(TextRange::at(body.start(), '\\'.text_len()));
        for line in lines {
            self.insert(line, indent.clone());
        }
        if content.end() < body.end() {
            self.delete(TextRange::at(content.end(), '\\'.text_len()));
            self.insert(body.end(), indent);
        } else {
            self.insert(body.end(), format!("{}{indent}", opening.as_str()));
        }
        true
    }

    /// write the string whose body is `body`, which basedpython would dedent, as one it does
    /// not: one that opens with a newline by an escape of it, or, where there is no escape —
    /// the string is raw, or is in a replacement field — one written beside another, which is
    /// empty
    fn keep_undedented(&mut self, string: TextRange, body: TextRange, flags: AnyStringFlags) {
        let edit = if flags.prefix().is_raw() || self.fields > 0 {
            let prefix = match flags.prefix() {
                AnyStringPrefix::Template(_) => "t",
                _ => "",
            };
            let quote = flags.quote_style().as_char();
            Edit::insertion(format!(" {prefix}{quote}{quote}"), string.end())
        } else {
            Edit::insertion("\\n\\".to_owned(), body.start())
        };
        self.undedented.push(Fix::safe_edit(edit));
    }

    /// the edits without which a string of `suite` would hold other text in basedpython, or an
    /// error where the program reads the source text one of them changes
    pub(crate) fn undedented(&self, suite: &[Stmt]) -> Result<Vec<Fix>, String> {
        let rewritten = |expression: TextRange| {
            self.undedented
                .iter()
                .flat_map(Fix::edits)
                .any(|edit| rewrites_expression(edit.range(), expression, expression))
        };
        if let Some(read) = read_expressions(suite)
            .into_iter()
            .find(|read| rewritten(*read))
        {
            return Err(format!(
                "a t-string's field reports its source text, `{}`, in which basedpython would \
                 dedent a string. Write that string outside the t-string",
                &self.source[read]
            ));
        }
        let mut edits = self.undedented.clone();
        edits.extend(take_apart(self.source, suite, rewritten)?);
        Ok(edits)
    }

    fn delete(&mut self, range: TextRange) {
        self.edits.push(Fix::safe_edit(Edit::range_deletion(range)));
    }

    fn insert(&mut self, at: TextSize, text: String) {
        self.edits.push(Fix::safe_edit(Edit::insertion(text, at)));
    }

    /// the indentation of the line `at` is on
    fn line_indent(&self, at: TextSize) -> &'src str {
        let line = self.source.line_str(at);
        &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
    }
}

/// the ranges of an f- or t-string's replacement fields, braces included
fn field_ranges(elements: &InterpolatedStringElements) -> Vec<TextRange> {
    elements.interpolations().map(Ranged::range).collect()
}

impl<'ast> Visitor<'ast> for IndentString<'_> {
    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        match stmt {
            Stmt::FunctionDef(function) => self.note_docstring(&function.body),
            Stmt::ClassDef(class) => self.note_docstring(&class.body),
            _ => {}
        }
        walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &'ast Expr) {
        match expr {
            Expr::StringLiteral(s) => {
                if let Some(part) = s.as_single_part_string() {
                    self.check(part.range(), part.flags.into(), &[]);
                }
            }
            Expr::FString(s) => {
                if let Some(part) = s.as_single_part_fstring() {
                    let fields = field_ranges(&part.elements);
                    self.check(part.range(), part.flags.into(), &fields);
                }
            }
            Expr::TString(s) => {
                if let Some(part) = s.as_single_part_tstring() {
                    let fields = field_ranges(&part.elements);
                    self.check(part.range(), part.flags.into(), &fields);
                }
            }
            _ => {}
        }
        let interpolated = expr.is_f_string_expr() || expr.is_t_string_expr();
        self.fields += usize::from(interpolated);
        walk_expr(self, expr);
        self.fields -= usize::from(interpolated);
    }
}

#[cfg(test)]
mod tests {
    use crate::{Config, reverse_transpile};
    use indoc::indoc;

    fn check(input: &str, expected: &str) {
        assert_eq!(
            reverse_transpile(input, &Config::test_default()).unwrap(),
            expected
        );
    }

    // basic forms

    #[test]
    fn basic_indent() {
        check(
            "text = \"\"\"\\\nsome-text\\\n\"\"\"\n",
            indoc! {r#"
                text = """
                    some-text
                    """
            "#},
        );
    }

    #[test]
    fn multiline_content() {
        check(
            "text = \"\"\"\\\nline 1\nline 2\\\n\"\"\"\n",
            indoc! {r#"
                text = """
                    line 1
                    line 2
                    """
            "#},
        );
    }

    #[test]
    fn single_quoted_triple() {
        check(
            "text = '''\\\nhello\\\n'''\n",
            "text = '''\n    hello\n    '''\n",
        );
    }

    // form 2: closing """ on same line as last content character

    #[test]
    fn form2_no_content_indent() {
        check(
            "text = \"\"\"\\\nsome-text\"\"\"\n",
            "text = \"\"\"\n    some-text\n    \"\"\"\n",
        );
    }

    #[test]
    fn form2_nested_in_function() {
        check(
            "def foo():\n    text = \"\"\"\\\na\n  b\"\"\"\n",
            "def foo():\n    text = \"\"\"\n        a\n          b\n        \"\"\"\n",
        );
    }

    /// an indent every line has is stripped from a dedented string, and a blank line of one
    /// holds no whitespace, so no dedented string holds these
    #[test]
    fn text_no_dedented_string_holds_is_unchanged() {
        for source in [
            "text = \"\"\"\\\n  some-text\"\"\"\n",
            "text = \"\"\"\\\n  line 1\n  line 2\"\"\"\n",
            "text = \"\"\"\\\n  line 1\n  line 2\\\n\"\"\"\n",
            "text = \"\"\"\\\na\n  \nb\\\n\"\"\"\n",
            "text = \"\"\"\\\n\\\n\"\"\"\n",
            "text = \"\"\"\\\n\"\"\"\n",
        ] {
            check(source, source);
        }
    }

    /// a line that starts inside a replacement field is code, and a string nested there keeps
    /// the text it has
    #[test]
    fn a_line_starting_in_a_field_is_left_as_written() {
        check(
            "text = f\"\"\"\\\na {'''p\nq'''} b\nc {1 +\n 2 = } d\\\n\"\"\"\n",
            "text = f\"\"\"\n    a {'''p\nq'''} b\n    c {1 +\n 2 = } d\n    \"\"\"\n",
        );
    }

    /// what is reversed inside a replacement field is written with the string around it
    #[test]
    fn a_field_is_reversed_too() {
        check(
            "text = f\"\"\"\\\na {\"\"\"\\\nb\n  c\\\n\"\"\"} {x if x is not None else 1}\\\n\"\"\"\n",
            "text = f\"\"\"\n    a {\"\"\"\n    b\n      c\n    \"\"\"} {x ?? 1}\n    \"\"\"\n",
        );
    }

    /// python does not dedent a string written the way a dedented one is, so it is written as
    /// one basedpython does not dedent either
    #[test]
    fn a_string_python_does_not_dedent_is_not_dedented() {
        check(
            "text = \"\"\"\n    hello\n    \"\"\"\n",
            "text = \"\"\"\\n\\\n    hello\n    \"\"\"\n",
        );
        check(
            "text = rf'''\n    {x}\n    '''.strip()\n",
            "text = rf'''\n    {x}\n    ''' ''.strip()\n",
        );
        // the closing quotes past the text are an error in basedpython
        check(
            "def f():\n    \"\"\"\n  doc\n    \"\"\"\n",
            "def f():\n    \"\"\"\\n\\\n  doc\n    \"\"\"\n",
        );
        for source in [
            "text = b\"\"\"\n    hello\n    \"\"\"\n",
            "text = \"\"\"\n    hello\n    \"\"\" \"x\"\n",
        ] {
            check(source, source);
        }
    }

    /// python 3.11 allows no backslash in a replacement field
    #[test]
    fn a_string_in_a_field_is_kept_undedented_without_a_backslash() {
        for newline in ["\n", "\r\n"] {
            check(
                &"text = f'''{\"\"\"\n    a\n    \"\"\"!r:>9}'''\n".replace('\n', newline),
                &"text = f'''{\"\"\"\n    a\n    \"\"\" \"\"!r:>9}'''\n".replace('\n', newline),
            );
        }
    }

    /// a `=` field prints the source between its braces, so it is taken apart to keep both the
    /// text it prints and the value
    #[test]
    fn a_printed_field_holding_a_string_kept_undedented_is_taken_apart() {
        for newline in ["\n", "\r\n"] {
            check(
                &"text = f'''a{ (\"\"\"\n    b\n    \"\"\") = :>9}c'''\n".replace('\n', newline),
                &"text = f'''a (\"\"\"\\n    b\\n    \"\"\") = {(\"\"\"\n    b\n    \"\"\" \"\"):>9}c'''\n"
                    .replace('\n', newline),
            );
        }
        // a raw string cannot hold the line endings the field prints
        check(
            "text = rf'a{\"\"\"\n    b\n    \"\"\"=}c'\n",
            "text = rf'a' \"\\\"\\\"\\\"\\n    b\\n    \\\"\\\"\\\"=\" rf'{(\"\"\"\n    b\n    \"\"\" \"\")!r}c'\n",
        );
        check(
            "text = fR'{\"\"\"\n    b\n    \"\"\"=}'\n",
            "text = fR'' \"\\\"\\\"\\\"\\n    b\\n    \\\"\\\"\\\"=\" Rf'{(\"\"\"\n    b\n    \"\"\" \"\")!r}'\n",
        );
        // nothing else a `=` field holds is reversed
        check(
            "text = f'''{\"\"\"\\\nb\\\n\"\"\" + (x if x is not None else y)=}'''\n",
            "text = f'''{\"\"\"\\\nb\\\n\"\"\" + (x if x is not None else y)=}'''\n",
        );
    }

    /// nothing keeps the text a t-string's field reports while keeping the value of a string in it
    #[test]
    fn a_template_field_holding_a_string_python_does_not_dedent_is_refused() {
        for source in [
            "text = t'''{\"\"\"\n    a\n    \"\"\"}'''\n",
            // nor can a raw string that ends in a backslash be written
            "text = rf'\\{\"\"\"\n    a\n    \"\"\"=}'\n",
        ] {
            assert!(
                reverse_transpile(source, &Config::test_default()).is_err(),
                "{source}"
            );
        }
        let source = "text = t'''{\"\"\"a\n    \"\"\"}'''\n";
        check(source, source);
    }

    /// a `\r` the text ends in is no line ending of its own beside a `\n`
    #[test]
    fn a_text_ending_in_a_carriage_return_is_unchanged() {
        for source in [
            "text = \"\"\"\\\na\r\\\n\"\"\"\n",
            "text = \"\"\"\\\na\r\"\"\"\n",
        ] {
            check(source, source);
        }
    }

    /// a docstring's readers strip its indent themselves
    #[test]
    fn a_docstring_is_unchanged() {
        let source = "\"\"\"\n    module\n    \"\"\"\nclass A:\n    \"\"\"\n    class\n    \"\"\"\n    def f(self):\n        \"\"\"\n        doc\n        \"\"\"\n";
        check(source, source);
    }

    #[test]
    fn a_source_whose_lines_end_with_crlf() {
        check(
            "text = \"\"\"\\\r\na\r\n\r\nb\\\r\n\"\"\"\r\nc = \"\"\"\r\n    d\r\n    \"\"\"\r\ne = \"\"\"\\\r\nf\"\"\"\r\n",
            "text = \"\"\"\r\n    a\r\n\r\n    b\r\n    \"\"\"\r\nc = \"\"\"\\n\\\r\n    d\r\n    \"\"\"\r\ne = \"\"\"\r\n    f\r\n    \"\"\"\r\n",
        );
    }

    // prefixed strings

    #[test]
    fn fstring_indent() {
        check(
            "a = \"asdf\"\ntext = f\"\"\"\\\nstart{a}\\\n\"\"\"\n",
            indoc! {r#"
                a = "asdf"
                text = f"""
                    start{a}
                    """
            "#},
        );
    }

    #[test]
    fn tstring_indent() {
        check(
            "a = \"asdf\"\ntext = t\"\"\"\\\nstart{a}\\\n\"\"\"\n",
            indoc! {r#"
                a = "asdf"
                text = t"""
                    start{a}
                    """
            "#},
        );
    }

    /// a raw string's backslashes are text, so it holds no line continuation to read
    #[test]
    fn rstring_unchanged() {
        let source = "text = r\"\"\"\\\nhello\\\n\"\"\"\n";
        check(source, source);
    }

    /// a `\\` before the closing line is an escaped backslash, and the newline after it
    /// is part of the string
    #[test]
    fn escaped_backslash_before_the_closing_line_unchanged() {
        let source = "text = \"\"\"\\\nhello\\\\\n\"\"\"\n";
        check(source, source);
    }

    #[test]
    fn unicode_prefix_indent() {
        check(
            "text = u\"\"\"\\\nhello\\\n\"\"\"\n",
            "text = u\"\"\"\n    hello\n    \"\"\"\n",
        );
    }

    // indentation context

    #[test]
    fn nested_in_function() {
        // forward transform strips all content indent → content lands at col 0
        // reverse re-indents relative to the containing line (4 spaces → 8 spaces)
        check(
            "def foo():\n    text = \"\"\"\\\nsome-text\\\n\"\"\"\n",
            indoc! {r#"
                def foo():
                    text = """
                        some-text
                        """
            "#},
        );
    }

    // no-match cases

    #[test]
    fn inline_triple_unchanged() {
        // no \<newline> after opening — not the python polyfill form
        check("text = \"\"\"hello\"\"\"\n", "text = \"\"\"hello\"\"\"\n");
    }

    #[test]
    fn plain_newline_after_open_unchanged() {
        // newline but no backslash — already in basedpython form, leave alone
        check(
            "text = \"\"\"\nhello\n\"\"\"\n",
            "text = \"\"\"\nhello\n\"\"\"\n",
        );
    }

    #[test]
    fn bare_newline_before_close_unchanged() {
        // opening has \<newline> but content ends with bare \n before closing """
        // (not form 1 or form 2 — leave alone)
        check(
            "text = \"\"\"\\\nhello\n\"\"\"\n",
            "text = \"\"\"\\\nhello\n\"\"\"\n",
        );
    }

    #[test]
    fn single_quoted_non_triple_unchanged() {
        check("text = \"hello\"\n", "text = \"hello\"\n");
    }

    // round-trip: transpile(reverse_transpile(py)) matches transpile(basedpython)

    #[test]
    fn round_trip_basic() {
        let py = "text = \"\"\"\\\nsome-text\\\n\"\"\"\n";
        let bp = indoc! {r#"
            text = """
                some-text
                """
        "#};
        let config = &crate::Config::default();
        let from_py = crate::transpile(&reverse_transpile(py, config).unwrap(), config).unwrap();
        let from_bp = crate::transpile(bp, config).unwrap();
        assert_eq!(from_py, from_bp);
    }

    #[test]
    fn round_trip_multiline() {
        let py = "text = \"\"\"\\\nline 1\nline 2\\\n\"\"\"\n";
        let bp = indoc! {r#"
            text = """
                line 1
                line 2
                """
        "#};
        let config = &crate::Config::default();
        let from_py = crate::transpile(&reverse_transpile(py, config).unwrap(), config).unwrap();
        let from_bp = crate::transpile(bp, config).unwrap();
        assert_eq!(from_py, from_bp);
    }
}
