//! strips common indentation from triple-quoted multiline strings

use ruff_python_ast::str::{Dedent, dedent, normalize_newlines};
use ruff_python_ast::str_prefix::AnyStringPrefix;
use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{
    AnyStringFlags, Expr, InterpolatedStringElement, InterpolatedStringElements, ModModule, Stmt,
    StringFlags,
};
use ruff_text_size::{Ranged, TextLen, TextRange, TextSize};

use ty_python_semantic::fstring_fields::FStringFields;

use super::ast_driver::{AstPass, Fragment, PassContext};

pub(crate) struct DedentString<'src> {
    source: &'src str,
}

impl<'src> DedentString<'src> {
    pub(crate) fn new(source: &'src str) -> Self {
        Self { source }
    }
}

impl AstPass for DedentString<'_> {
    fn run(&self, module: &mut ModModule, ctx: &mut PassContext) {
        let mut state = State {
            source: self.source,
            fields: &ctx.fstring_fields,
            templates: Vec::new(),
            strings: Vec::new(),
            reads_text: false,
            errors: Vec::new(),
        };
        for stmt in &module.body {
            state.visit_stmt(stmt);
        }
        let State {
            templates,
            strings,
            reads_text,
            errors,
            ..
        } = state;
        if reads_text {
            ctx.runtime.insert(crate::runtime::TEXT);
        }
        ctx.template_edits.extend(templates);
        ctx.template_edits.extend(
            strings
                .into_iter()
                .map(|(range, value)| (range, vec![Fragment::Str(value)])),
        );
        ctx.errors.extend(errors);
    }
}

struct State<'src> {
    source: &'src str,
    /// where a literal sits in an f-string's replacement field, which before python 3.12
    /// holds no line continuation
    fields: &'src FStringFields,
    /// a literal written to hold the text of the runs its dedent keeps, copied from the source
    templates: Vec<(TextRange, Vec<Fragment>)>,
    /// a plain literal written as the string it holds, where it has no literal spelling
    strings: Vec<(TextRange, String)>,
    /// whether an edit calls [`crate::runtime::TEXT`]
    reads_text: bool,
    errors: Vec<String>,
}

impl State<'_> {
    /// dedent the lone literal `string`, whose literal text — the text that is not a
    /// replacement field — is `literals`, or all of its body when that is `None`, and
    /// whose replacement fields are `fields`
    fn dedent(
        &mut self,
        string: TextRange,
        flags: AnyStringFlags,
        literals: Option<Vec<TextRange>>,
        fields: &[TextRange],
    ) {
        match dedent(self.source, string, flags, fields) {
            Dedent::Unchanged => {}
            Dedent::Invalid(error) => self.errors.push(error.to_string()),
            Dedent::Runs { runs, .. } if !self.fields.holds_escapes(string) => {
                self.dedent_in_field(string, flags, &runs, literals.is_none());
            }
            Dedent::Runs { runs, .. } => {
                let written = dedented_literal(self.source, string, flags, &runs, literals);
                self.templates.push((string, written));
            }
        }
    }

    /// dedent `string`, which sits in an f-string's replacement field where no backslash can
    /// be written, so neither a line continuation nor an escape: the text of `runs` follows
    /// the opening quote. what the field holds the author wrote without a backslash too. text
    /// ending in its quote would close the literal early, so a plain literal is then written as
    /// the string it holds, and an f-string writes the quotes it ends in in a replacement field
    /// of its own, as their code points. a t-string can't do that, since the field would be an
    /// interpolation of its template, but no t-string sits in a field before 3.12
    fn dedent_in_field(
        &mut self,
        string: TextRange,
        flags: AnyStringFlags,
        runs: &[TextRange],
        plain: bool,
    ) {
        let content: String = runs
            .iter()
            .map(|run| normalize_newlines(&self.source[*run]))
            .collect();
        let quote_char = flags.quote_style().as_char();
        let opener = &self.source[TextRange::at(string.start(), flags.opener_len())];
        let mut written = vec![Fragment::Lit(opener.to_owned())];
        if !content.ends_with(quote_char) {
            push_runs(self.source, runs, &mut written);
            written.push(Fragment::Lit(flags.quote_str().to_owned()));
            self.templates.push((string, written));
        } else if plain {
            self.strings.push((string, content));
        } else if let AnyStringPrefix::Format(_) = flags.prefix() {
            let quotes = &content[content.trim_end_matches(quote_char).len()..];
            // a run ends at the end of a line, so the quotes ending the text end the last one
            if let Some((last, runs)) = runs.split_last() {
                push_runs(self.source, runs, &mut written);
                let text = last.sub_end(quotes.text_len());
                if !text.is_empty() {
                    written.push(Fragment::Src(text));
                }
            }
            written.push(Fragment::Lit(format!(
                "{{{}}}{}",
                super::ast_driver::text_call(quotes),
                flags.quote_str()
            )));
            self.templates.push((string, written));
            self.reads_text = true;
        } else {
            self.errors.push(format!(
                "the dedented string `{}` ends with its own quote, which an f-string replacement \
                field before python 3.12 cannot hold",
                content.escape_debug()
            ));
        }
    }
}

/// the text of `runs`, each passed through from `source`. a run ends its own line, so the `\r`
/// ending one is written as the `\n` python reads it as: before the `\n` a blank line leaves it
/// would read as one line ending with it
fn push_runs(source: &str, runs: &[TextRange], fragments: &mut Vec<Fragment>) {
    for run in runs.iter().filter(|run| !run.is_empty()) {
        match source[*run].strip_suffix('\r') {
            Some(line) => {
                if !line.is_empty() {
                    fragments.push(Fragment::Src(TextRange::at(run.start(), line.text_len())));
                }
                fragments.push(Fragment::Lit("\n".to_owned()));
            }
            None => fragments.push(Fragment::Src(*run)),
        }
    }
}

impl<'ast> Visitor<'ast> for State<'_> {
    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &'ast Expr) {
        match expr {
            Expr::StringLiteral(string_expr) => {
                if let Some(part) = string_expr.as_single_part_string() {
                    self.dedent(part.range(), part.flags.into(), None, &[]);
                }
            }
            Expr::FString(string_expr) => {
                if let Some(fstring) = string_expr.as_single_part_fstring() {
                    let literals = literal_ranges(&fstring.elements);
                    let fields = field_ranges(&fstring.elements);
                    self.dedent(
                        fstring.range(),
                        fstring.flags.into(),
                        Some(literals),
                        &fields,
                    );
                }
            }
            Expr::TString(string_expr) => {
                if let Some(tstring) = string_expr.as_single_part_tstring() {
                    let literals = literal_ranges(&tstring.elements);
                    let fields = field_ranges(&tstring.elements);
                    self.dedent(
                        tstring.range(),
                        tstring.flags.into(),
                        Some(literals),
                        &fields,
                    );
                }
            }
            _ => {}
        }
        walk_expr(self, expr);
    }
}

/// the ranges of an f- or t-string's literal text, including the literal text of
/// its format specs, which a raw prefix makes raw too, in source order
fn literal_ranges(elements: &InterpolatedStringElements) -> Vec<TextRange> {
    let mut ranges = Vec::new();
    let mut pending = vec![elements];
    while let Some(elements) = pending.pop() {
        for element in elements {
            match element {
                InterpolatedStringElement::Literal(literal) => ranges.push(literal.range()),
                InterpolatedStringElement::Interpolation(interpolation) => {
                    if let Some(spec) = &interpolation.format_spec {
                        pending.push(&spec.elements);
                    }
                }
            }
        }
    }
    ranges.sort_unstable_by_key(Ranged::start);
    ranges
}

/// the ranges of an f- or t-string's replacement fields, braces included
fn field_ranges(elements: &InterpolatedStringElements) -> Vec<TextRange> {
    elements.interpolations().map(Ranged::range).collect()
}

/// the literal `string` written so that it holds the text of `runs`, the runs of the
/// source its dedent keeps, each copied from where it is in the source
///
/// the text is written between a quote ending in a line continuation and a line
/// continuation before the closing quote, so the literal keeps the lines it was written
/// on. a raw literal has no line continuation — its backslash and newline are both
/// text — so it is written as the plain literal that holds the same text instead: every
/// backslash and quote of its literal text, `literals` (in source order, or all of the
/// body when `None`), escaped
fn dedented_literal(
    source: &str,
    string: TextRange,
    flags: AnyStringFlags,
    runs: &[TextRange],
    literals: Option<Vec<TextRange>>,
) -> Vec<Fragment> {
    let quote = flags.quote_str();
    let opener = &source[TextRange::at(string.start(), flags.opener_len())];
    let mut prefix = opener[..opener.len() - quote.len()].to_owned();
    let raw = flags.prefix().is_raw();
    if raw {
        prefix.retain(|c| !matches!(c, 'r' | 'R'));
    }
    let quote_char = flags.quote_style().as_char();

    let mut fragments = vec![Fragment::Lit(format!("{prefix}{quote}\\\n"))];
    // the runs and the literal text are both in source order, so one pass over each
    // finds the literal text every character of the runs is in
    let mut literals = literals.map(|literals| literals.into_iter().peekable());
    if !raw {
        push_runs(source, runs, &mut fragments);
    }
    for run in runs.iter().filter(|_| raw) {
        let mut copied = run.start();
        for (index, c) in source[*run].char_indices() {
            let offset = run.start() + TextSize::try_from(index).unwrap_or_default();
            let is_literal = match &mut literals {
                None => true,
                Some(literals) => {
                    while literals
                        .next_if(|literal| literal.end() <= offset)
                        .is_some()
                    {}
                    literals
                        .peek()
                        .is_some_and(|literal| literal.contains(offset))
                }
            };
            if (c == '\\' || c == quote_char) && is_literal {
                if copied < offset {
                    fragments.push(Fragment::Src(TextRange::new(copied, offset)));
                }
                fragments.push(Fragment::Lit("\\".to_owned()));
                copied = offset;
            }
        }
        push_runs(source, &[TextRange::new(copied, run.end())], &mut fragments);
    }
    fragments.push(Fragment::Lit(format!("\\\n{quote}")));
    fragments
}

#[cfg(test)]
mod tests {
    use crate::python_passthrough::unchanged;
    use crate::{Config, transpile};
    use indoc::indoc;

    fn check(input: &str, expected: &str) {
        check_at(Config::test_default().min_version, input, expected);
    }

    fn check_at(min_version: crate::PythonVersion, input: &str, expected: &str) {
        let config = Config {
            min_version,
            ..Config::test_default()
        };
        assert_eq!(
            transpile(input, &config).unwrap(),
            crate::python_passthrough::lazify_expected(expected)
        );
    }

    /// before 3.12 a replacement field holds no backslash, so a dedented literal in one
    /// follows its opening quote with no line continuation, and one ending in its quote is
    /// written as the string it holds. an f-string writes the quotes it ends in in a field
    #[test]
    fn a_dedent_in_an_f_string_value_has_no_line_continuation() {
        check_at(
            crate::PythonVersion::PY311,
            "text = f\"\"\"{'''\n    a\n      b\n    '''}\"\"\"\n",
            "text = f\"\"\"{'''a\n  b'''}\"\"\"\n",
        );
        let out = transpile(
            "text = f\"\"\"{'''\n    it's'\n    '''}\"\"\"\n",
            &Config {
                min_version: crate::PythonVersion::PY311,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            out.contains("text = f\"\"\"{_by_text(105, 116, 39, 115, 39)}\"\"\""),
            "{out}"
        );
        let out = transpile(
            "y = 1\ntext = f\"\"\"{f'''\n    it{y}''\n    '''}\"\"\"\n",
            &Config {
                min_version: crate::PythonVersion::PY311,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            out.contains("text = f\"\"\"{f'''it{y}{_by_text(39, 39)}'''}\"\"\""),
            "{out}"
        );
    }

    /// what lowers in the replacement field of such a literal is written in it
    #[test]
    fn a_dedent_in_an_f_string_value_keeps_what_lowers_in_it() {
        for (source, written) in [
            (
                "y: int? = 1\ntext = f\"\"\"{f'''\n    a {y ?? 2\n      } b\n    c\n    '''}\"\"\"\n",
                "text = f\"\"\"{f'''a {y if y is not None else 2\n      } b\nc'''}\"\"\"\n",
            ),
            (
                "y: int? = 1\ntext = f\"\"\"{f'''\n    a {y ?? 2}\n    b''\n    '''}\"\"\"\n",
                "text = f\"\"\"{f'''a {y if y is not None else 2}\nb{_by_text(39, 39)}'''}\"\"\"\n",
            ),
        ] {
            let out = transpile(
                source,
                &Config {
                    min_version: crate::PythonVersion::PY311,
                    ..Config::test_default()
                },
            )
            .unwrap();
            assert!(out.contains(written), "{out}");
        }
    }

    #[test]
    fn basic_dedent() {
        check(
            indoc! {r#"
                text = """
                    start-of-line
                    |
                    """
            "#},
            indoc! {r#"
                text = """\
                start-of-line
                |\
                """
            "#},
        );
    }

    #[test]
    fn fstring_dedent() {
        check(
            indoc! {r#"
                a = "asdf"
                text = f"""
                    start-of-line{a}
                    |
                    """
            "#},
            indoc! {r#"
                a = "asdf"
                text = f"""\
                start-of-line{a}
                |\
                """
            "#},
        );
    }

    /// t-strings are 3.14 syntax, so the target has to be one that can run them
    #[test]
    fn tstring_dedent() {
        check_at(
            crate::PythonVersion::PY314,
            indoc! {r#"
                a = "asdf"
                text = t"""
                    start-of-line{a}
                    |
                    """
            "#},
            indoc! {r#"
                a = "asdf"
                text = t"""\
                start-of-line{a}
                |\
                """
            "#},
        );
    }

    /// a raw literal has no line continuation, its backslash and newline both
    /// being text, so it is written as the plain literal holding the same text
    #[test]
    fn rstring_dedent() {
        check(
            indoc! {r#"
                text = r"""
                    \d+ "quoted"
                    |\
                    """
            "#},
            indoc! {r#"
                text = """\
                \\d+ \"quoted\"
                |\\\
                """
            "#},
        );
    }

    /// only the literal text of a raw f-string is escaped: a replacement field
    /// is code, and the literal text of its format spec is raw too
    #[test]
    fn raw_fstring_dedent() {
        check(
            indoc! {r#"
                a = "asdf"
                text = Rf"""
                    \w{a!r:\>10}
                    """
            "#},
            indoc! {r#"
                a = "asdf"
                text = f"""\
                \\w{a!r:\\>10}\
                """
            "#},
        );
    }

    /// a line that starts inside a replacement field is code, which keeps every character
    /// it was written with: a string nested there keeps its own indentation
    #[test]
    fn a_line_starting_in_a_field_is_left_as_written() {
        check(
            indoc! {r#"
                text = f"""
                    x {'''p
                        q'''} y
                    """
            "#},
            indoc! {r#"
                text = f"""\
                x {'''p
                        q'''} y\
                """
            "#},
        );
    }

    /// a dedented string nested in a replacement field is dedented by its own lines, inside
    /// the dedent of the string around it. a field reuses the quotes around it from 3.12
    #[test]
    fn a_dedented_string_in_a_field_is_dedented_by_its_own_lines() {
        check_at(
            crate::PythonVersion::PY312,
            indoc! {r#"
                text = f"""
                    outer {"""
                        inner
                          more
                        """} end
                    """
            "#},
            indoc! {r#"
                text = f"""\
                outer {"""\
                inner
                  more\
                """} end\
                """
            "#},
        );
    }

    /// what a lowering makes of a replacement field written over several lines lands in the
    /// one run of source that holds all of the field
    #[test]
    fn a_lowering_in_a_field_over_several_lines_is_applied() {
        check(
            indoc! {r#"
                class A:
                    b: int = 3

                a: A | None = A()
                text = f"""
                    value {a?.
                        b} end
                    """
            "#},
            indoc! {r#"
                class A:
                    b: int = 3

                a: A | None = A()
                text = f"""\
                value {(None if a is None else a.b)} end\
                """
            "#},
        );
    }

    /// a line ends at `\r\n` or a lone `\r` as it does at `\n`, so a source written with
    /// either is dedented. each line keeps its own ending, which python reads as `\n`
    #[test]
    fn a_string_whose_lines_end_with_crlf_is_dedented() {
        check(
            "text = \"\"\"\r\n    a\r\n      b\r\n    \"\"\"\r\n",
            "text = \"\"\"\\\na\r\n  b\\\n\"\"\"\r\n",
        );
        check(
            "text = f\"\"\"\r    {1}a\r    \"\"\"\r",
            "text = f\"\"\"\\\n{1}a\\\n\"\"\"\r",
        );
    }

    /// the quotes that close a literal are its own, whatever other quotes it holds
    #[test]
    fn single_quoted_triple_holding_double_quotes() {
        check(
            indoc! {r#"
                text = '''
                    say """hi"""
                    '''
            "#},
            indoc! {r#"
                text = '''\
                say """hi"""\
                '''
            "#},
        );
    }

    #[test]
    fn multiline_content() {
        check(
            indoc! {r#"
                text = """
                    line 1
                    line 2
                    """
            "#},
            indoc! {r#"
                text = """\
                line 1
                line 2\
                """
            "#},
        );
    }

    #[test]
    fn single_quoted_triple() {
        check(
            "text = '''\n    hello\n    '''\n",
            "text = '''\\\nhello\\\n'''\n",
        );
    }

    #[test]
    fn single_quoted_unchanged() {
        check("text = \"hello\"\n", "text = \"hello\"\n");
    }

    #[test]
    fn not_indented_unchanged() {
        // no common indent → no transform
        check(
            "text = \"\"\"\nhello\n\"\"\"\n",
            "text = \"\"\"\nhello\n\"\"\"\n",
        );
    }

    #[test]
    fn inline_triple_unchanged() {
        // no leading newline → no transform
        check("text = \"\"\"hello\"\"\"\n", "text = \"\"\"hello\"\"\"\n");
    }

    #[test]
    fn unicode_prefix_dedented() {
        check(
            "text = u\"\"\"\n    hello\n    \"\"\"\n",
            "text = u\"\"\"\\\nhello\\\n\"\"\"\n",
        );
    }

    #[test]
    fn closing_more_indented_errors() {
        let err = transpile(
            indoc! {r#"
                text = """
                  asdf
                    """
            "#},
            &Config::test_default(),
        )
        .unwrap_err();
        assert!(
            err.contains("closing") && err.contains("indented more"),
            "got: {err}"
        );
    }

    #[test]
    fn closing_more_indented_zero_content_indent_errors() {
        let err = transpile(
            indoc! {r#"
                text = """
                asdf
                    """
            "#},
            &Config::test_default(),
        )
        .unwrap_err();
        assert!(err.contains("indented more"), "got: {err}");
    }

    /// the newline a `\\` ending the last line continues past is the one the dedent drops
    #[test]
    fn a_line_continuation_ending_the_last_line_errors() {
        for source in [
            "text = \"\"\"\n    a\\\n    \"\"\"\n",
            "text = \"\"\"\n    a\\\\\\\n    \"\"\"\n",
            "text = f\"\"\"\n    {a}\\\n    \"\"\"\n",
        ] {
            let err = transpile(source, &Config::test_default()).unwrap_err();
            assert!(err.contains("line continuation"), "{source:?} got: {err}");
        }
    }

    /// an escaped backslash is no line continuation, and a raw string has none
    #[test]
    fn a_backslash_ending_the_last_line_as_text() {
        check(
            "text = \"\"\"\n    a\\\\\n    \"\"\"\n",
            "text = \"\"\"\\\na\\\\\\\n\"\"\"\n",
        );
        check(
            "text = r\"\"\"\n    a\\\n    \"\"\"\n",
            "text = \"\"\"\\\na\\\\\\\n\"\"\"\n",
        );
    }

    #[test]
    fn closing_equal_indent_ok() {
        // closing at exactly the content's min indent — fine, dedents to col 0
        check(
            indoc! {r#"
                text = """
                    asdf
                    """
            "#},
            indoc! {r#"
                text = """\
                asdf\
                """
            "#},
        );
    }

    #[test]
    fn closing_more_indented_blank_content_unchanged() {
        // no real text inside the triple; the over-indent rule doesn't apply
        check(
            "text = \"\"\"\n\n    \"\"\"\n",
            "text = \"\"\"\n\n    \"\"\"\n",
        );
    }

    #[test]
    fn python_unchanged() {
        unchanged(indoc! {r#"
            text = """
                hello
                """
        "#});
    }
}
