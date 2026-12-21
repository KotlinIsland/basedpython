use ruff_db::PythonFile;
use ruff_db::diagnostic::{Diagnostic, DiagnosticId, Severity};
use ruff_db::files::File;
use ruff_db::parsed::parsed_module;
use ruff_db::source::source_text;
use thiserror::Error;
use tracing::Level;

pub use range::format_range;
use ruff_formatter::prelude::*;
use ruff_formatter::{FormatError, Formatted, PrintError, Printed, SourceCode, format, write};
use ruff_python_ast::token::Tokens;
use ruff_python_ast::{AnyNodeRef, Mod};
use ruff_python_parser::{ParseError, ParseOptions, Parsed, parse};
use ruff_python_trivia::TriviaRanges;
use ruff_text_size::{Ranged, TextRange};

use crate::comments::{
    Comments, SourceComment, has_skip_comment, leading_comments, trailing_comments,
};
pub use crate::context::PyFormatContext;
pub use crate::db::Db;
pub use crate::options::{
    AssignmentAlignment, DocstringCode, DocstringCodeLineWidth, MagicTrailingComma,
    NestedStringQuoteStyle, PreviewMode, PyFormatOptions, QuoteStyle,
};
use crate::range::is_logical_line;
pub use crate::shared_traits::{AsFormat, FormattedIter, FormattedIterExt, IntoFormat};

pub(crate) mod builders;
pub mod cli;
mod comments;
pub(crate) mod context;
mod db;
pub(crate) mod expression;
mod generated;
pub(crate) mod module;
mod options;
pub(crate) mod other;
pub(crate) mod pattern;
mod prelude;
mod preview;
mod range;
mod shared_traits;
pub(crate) mod statement;
pub(crate) mod string;
pub(crate) mod type_param;
mod verbatim;

/// 'ast is the lifetime of the source code (input), 'buf is the lifetime of the buffer (output)
pub(crate) type PyFormatter<'ast, 'buf, 'state> = Formatter<'buf, 'state, PyFormatContext<'ast>>;

/// Rule for formatting a Python AST node.
pub(crate) trait FormatNodeRule<N>
where
    N: Ranged,
    for<'a> AnyNodeRef<'a>: From<&'a N>,
{
    fn fmt(&self, node: &N, f: &mut PyFormatter) -> FormatResult<()> {
        let node_ref = AnyNodeRef::from(node);
        let comments = f.context().comments();
        if !f.options().source_map_generation().is_enabled() && !comments.may_have_comment(node_ref)
        {
            return self.fmt_fields(node, f);
        }

        let comments = comments.clone();
        let node_comments = comments.leading_dangling_trailing(node_ref);

        leading_comments(node_comments.leading).fmt(f)?;

        // Emit source map information for nodes that are valid "narrowing" targets
        // in range formatting. Never emit source map information if they're disabled
        // for performance reasons.
        let emit_source_position = (is_logical_line(node_ref) || node_ref.is_mod_module())
            && f.options().source_map_generation().is_enabled();

        emit_source_position
            .then_some(source_position(node.start()))
            .fmt(f)?;

        self.fmt_fields(node, f)?;

        debug_assert!(
            node_comments
                .dangling
                .iter()
                .all(SourceComment::is_formatted),
            "The node has dangling comments that need to be formatted manually. Add the special dangling comments handling to `fmt_fields`."
        );

        write!(
            f,
            [
                emit_source_position.then_some(source_position(node.end())),
                trailing_comments(node_comments.trailing)
            ]
        )
    }

    /// Formats the node's fields.
    fn fmt_fields(&self, item: &N, f: &mut PyFormatter) -> FormatResult<()>;
}

#[derive(Error, Debug, PartialEq, Eq)]
pub enum FormatModuleError {
    #[error(transparent)]
    ParseError(#[from] ParseError),
    #[error(transparent)]
    FormatError(#[from] FormatError),
    #[error(transparent)]
    PrintError(#[from] PrintError),
}

impl FormatModuleError {
    pub fn range(&self) -> Option<TextRange> {
        match self {
            FormatModuleError::ParseError(parse_error) => Some(parse_error.range()),
            FormatModuleError::FormatError(_) | FormatModuleError::PrintError(_) => None,
        }
    }
}

impl From<&FormatModuleError> for Diagnostic {
    fn from(error: &FormatModuleError) -> Self {
        match error {
            FormatModuleError::ParseError(parse_error) => Diagnostic::new(
                DiagnosticId::InternalError,
                Severity::Error,
                &parse_error.error,
            ),
            FormatModuleError::FormatError(format_error) => {
                Diagnostic::new(DiagnosticId::InternalError, Severity::Error, format_error)
            }
            FormatModuleError::PrintError(print_error) => {
                Diagnostic::new(DiagnosticId::InternalError, Severity::Error, print_error)
            }
        }
    }
}

#[tracing::instrument(name = "format", level = Level::TRACE, skip_all)]
pub fn format_module_source(
    source: &str,
    options: PyFormatOptions,
) -> Result<Printed, FormatModuleError> {
    let source_type = options.source_type();
    let parsed = parse(source, ParseOptions::from(source_type))?;
    let trivia = TriviaRanges::from(parsed.tokens());
    let formatted = format_module_ast(&parsed, &trivia, source, options)?;
    Ok(formatted.print()?)
}

pub fn format_module_ast<'a>(
    parsed: &'a Parsed<Mod>,
    trivia: &'a TriviaRanges,
    source: &'a str,
    options: PyFormatOptions,
) -> FormatResult<Formatted<PyFormatContext<'a>>> {
    format_node(parsed.syntax(), parsed.tokens(), trivia, source, options)
}

fn format_node<'a, N>(
    syntax: &'a N,
    tokens: &'a Tokens,
    trivia: &'a TriviaRanges,
    source: &'a str,
    options: PyFormatOptions,
) -> FormatResult<Formatted<PyFormatContext<'a>>>
where
    N: AsFormat<PyFormatContext<'a>>,
    &'a N: Into<AnyNodeRef<'a>>,
{
    let source_code = SourceCode::new(source);
    let comments = Comments::from_ast(syntax, source_code, trivia, tokens);

    let context = PyFormatContext::new(options, source, comments, trivia, tokens)
        .with_assignment_alignment(syntax.into());

    let formatted = format!(context, [syntax.format()])?;
    formatted
        .context()
        .comments()
        .assert_all_formatted(source_code);
    Ok(formatted)
}

pub fn formatted_file(db: &dyn Db, file: File) -> Result<Option<String>, FormatModuleError> {
    let options = db.format_options(file);

    let parsed = parsed_module(db, PythonFile::new(db, file, options.target_version())).load(db);

    if let Some(first) = parsed.errors().first() {
        return Err(FormatModuleError::ParseError(first.clone()));
    }

    let tokens = parsed.tokens(db);
    let trivia = TriviaRanges::from(tokens);
    let source = source_text(db, file);

    let formatted = format_node(parsed.syntax(), tokens, &trivia, &source, options)?;
    let printed = formatted.print()?;

    if printed.as_code() == &*source {
        Ok(None)
    } else {
        Ok(Some(printed.into_code()))
    }
}

/// Public function for generating a printable string of the debug comments.
pub fn pretty_comments(parsed: &Parsed<Mod>, trivia: &TriviaRanges, source: &str) -> String {
    let source_code = SourceCode::new(source);
    let comments = Comments::from_ast(parsed.syntax(), source_code, trivia, parsed.tokens());

    std::format!("{comments:#?}", comments = comments.debug(source_code))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use anyhow::Result;
    use insta::assert_snapshot;

    use ruff_python_ast::PySourceType;
    use ruff_python_parser::{ParseOptions, parse};
    use ruff_python_trivia::TriviaRanges;
    use ruff_text_size::{TextRange, TextSize};

    use crate::{PyFormatOptions, format_module_ast, format_module_source, format_range};

    /// Very basic test intentionally kept very similar to the CLI
    #[test]
    fn basic() -> Result<()> {
        let input = r"
# preceding
if    True:
    pass
# trailing
";
        let expected = r"# preceding
if True:
    pass
# trailing
";
        let actual = format_module_source(input, PyFormatOptions::default())?
            .as_code()
            .to_string();
        assert_eq!(expected, actual);
        Ok(())
    }

    /// basedpython: a type mapping keeps its `in` rather than collapsing to a `:` bound
    #[test]
    fn type_mapping_round_trips_in_by_files() -> Result<()> {
        let input = "def f[T in (int, str)](): ...\n";
        let options = PyFormatOptions::from_extension(Path::new("test.by"));
        let actual = format_module_source(input, options)?.as_code().to_string();
        assert_eq!(input, actual);
        Ok(())
    }

    /// basedpython: anonymous named tuple type expressions format as
    /// `(name: T, name: T)` round-trip.
    #[test]
    fn anon_named_tuple_round_trip() -> Result<()> {
        let input = "a: (name: str, age: int)\n";
        let options = PyFormatOptions::from_extension(Path::new("test.by"));
        let actual = format_module_source(input, options)?.as_code().to_string();
        assert_eq!(input, actual);
        Ok(())
    }

    /// basedpython: anonymous named tuple in function parameter and return.
    #[test]
    fn anon_named_tuple_signature_round_trip() -> Result<()> {
        let input =
            "def f(x: (name: str, age: int)) -> (name: str, age: int):\n    return (\"asdf\", 1)\n";
        let options = PyFormatOptions::from_extension(Path::new("test.by"));
        let actual = format_module_source(input, options)?.as_code().to_string();
        assert_eq!(input, actual);
        Ok(())
    }

    /// basedpython: single-field anonymous named tuple does not get a
    /// trailing comma (it is not a degenerate single-element tuple).
    #[test]
    fn anon_named_tuple_single_field_round_trip() -> Result<()> {
        let input = "a: (only: int)\n";
        let options = PyFormatOptions::from_extension(Path::new("test.by"));
        let actual = format_module_source(input, options)?.as_code().to_string();
        assert_eq!(input, actual);
        Ok(())
    }

    /// basedpython: anonymous named tuple value construction `(name=v, ...)`
    /// round-trips with no spaces around `=` (Python keyword-argument style).
    #[test]
    fn anon_named_tuple_value_round_trip() -> Result<()> {
        let input = "a = (name=\"asdf\", age=20)\n";
        let options = PyFormatOptions::from_extension(Path::new("test.by"));
        let actual = format_module_source(input, options)?.as_code().to_string();
        assert_eq!(input, actual);
        Ok(())
    }

    /// basedpython: mixed positional + named value form round-trips.
    #[test]
    fn anon_named_tuple_mixed_value_round_trip() -> Result<()> {
        let input = "a = (1, name=\"a\")\n";
        let options = PyFormatOptions::from_extension(Path::new("test.by"));
        let actual = format_module_source(input, options)?.as_code().to_string();
        assert_eq!(input, actual);
        Ok(())
    }

    /// basedpython: mixed positional + named type form round-trips.
    #[test]
    fn anon_named_tuple_mixed_type_round_trip() -> Result<()> {
        let input = "a: (int, name: str)\n";
        let options = PyFormatOptions::from_extension(Path::new("test.by"));
        let actual = format_module_source(input, options)?.as_code().to_string();
        assert_eq!(input, actual);
        Ok(())
    }

    /// basedpython: a keyword subscript argument in value position round-trips —
    /// the field shares the `Named` encoding with the walrus, whose `:=` form
    /// would turn the field into an assignment.
    #[test]
    fn keyword_subscript_value_round_trip() -> Result<()> {
        let input = "x = A[foo=int]()\n";
        let options = PyFormatOptions::from_extension(Path::new("test.by"));
        let actual = format_module_source(input, options)?.as_code().to_string();
        assert_eq!(input, actual);
        Ok(())
    }

    /// basedpython: keyword subscript arguments in a type expression round-trip.
    /// The slice is an unparenthesized tuple of labelled fields, which is also
    /// the parameter-list encoding — printing it as one would parenthesize the
    /// slice and turn every `=` into `:`.
    #[test]
    fn keyword_subscript_type_expression_round_trip() -> Result<()> {
        let input = "def use(a: A[foo=int, bar=str]) -> None: ...\n";
        let options = PyFormatOptions::from_extension(Path::new("test.by"));
        let actual = format_module_source(input, options)?.as_code().to_string();
        assert_eq!(input, actual);
        Ok(())
    }

    /// basedpython: keyword subscript arguments mixed with positional ones.
    #[test]
    fn keyword_subscript_mixed_with_positional_round_trip() -> Result<()> {
        let input = "y: Two[bytes, foo=int]\n";
        let options = PyFormatOptions::from_extension(Path::new("test.by"));
        let actual = format_module_source(input, options)?.as_code().to_string();
        assert_eq!(input, actual);
        Ok(())
    }

    /// basedpython: a keyword subscript on a reified generic function call.
    #[test]
    fn keyword_subscript_reified_generic_call_round_trip() -> Result<()> {
        let input = "z = f[int, foo=str]()\n";
        let options = PyFormatOptions::from_extension(Path::new("test.by"));
        let actual = format_module_source(input, options)?.as_code().to_string();
        assert_eq!(input, actual);
        Ok(())
    }

    /// basedpython: a comment between a keyword subscript field's `=` and its
    /// value is a dangling comment on the field, the way it is for a walrus.
    #[test]
    fn keyword_subscript_dangling_comment() -> Result<()> {
        let input = "a = A[foo=  # why\n    int]\n";
        let expected = "a = A[\n    foo=  # why\n    int\n]\n";
        let options = PyFormatOptions::from_extension(Path::new("test.by"));
        let actual = format_module_source(input, options)?.as_code().to_string();
        assert_eq!(expected, actual);
        Ok(())
    }

    /// basedpython: use-site variance `out X` round-trips with no brackets
    /// around the inner type.
    #[test]
    fn use_site_variance_out_round_trip() -> Result<()> {
        let input = "a: list[out int]\n";
        let options = PyFormatOptions::from_extension(Path::new("test.by"));
        let actual = format_module_source(input, options)?.as_code().to_string();
        assert_eq!(input, actual);
        Ok(())
    }

    /// basedpython: use-site variance `in X` round-trips
    #[test]
    fn use_site_variance_in_round_trip() -> Result<()> {
        let input = "a: list[in int]\n";
        let options = PyFormatOptions::from_extension(Path::new("test.by"));
        let actual = format_module_source(input, options)?.as_code().to_string();
        assert_eq!(input, actual);
        Ok(())
    }

    /// basedpython: use-site variance `in out X` round-trips with the two
    /// keywords kept separated by a single space.
    #[test]
    fn use_site_variance_in_out_round_trip() -> Result<()> {
        let input = "a: list[in out int]\n";
        let options = PyFormatOptions::from_extension(Path::new("test.by"));
        let actual = format_module_source(input, options)?.as_code().to_string();
        assert_eq!(input, actual);
        Ok(())
    }

    /// basedpython: use-site variance round-trips in a slice element other than
    /// the first, where `in` reaches the parser through the comma-separated
    /// element path rather than the subscript prologue.
    #[test]
    fn use_site_variance_later_element_round_trip() -> Result<()> {
        for input in [
            "a: dict[out int, in str]\n",
            "a: dict[int, in str]\n",
            "a: X[in int, in out str, out bytes, int]\n",
        ] {
            let options = PyFormatOptions::from_extension(Path::new("test.by"));
            let actual = format_module_source(input, options)?.as_code().to_string();
            assert_eq!(input, actual);
        }
        Ok(())
    }

    /// basedpython: a `reified` type-parameter modifier round-trips. The keyword
    /// is consumed by the parser and survives only as a flag on the type
    /// parameter, so the formatter has to write it back out.
    #[test]
    fn reified_type_param_round_trip() -> Result<()> {
        for input in [
            "def f[reified T]() -> None: ...\n",
            "def f[reified *Ts]() -> None: ...\n",
            "def f[reified **Kwargs]() -> None: ...\n",
            "def f[T, reified U]() -> None: ...\n",
            "def f[reified T: int = str]() -> None: ...\n",
            "def f[reified out T]() -> None: ...\n",
            "def f[reified in out T]() -> None: ...\n",
        ] {
            let options = PyFormatOptions::from_extension(Path::new("test.by"));
            let actual = format_module_source(input, options)?.as_code().to_string();
            assert_eq!(input, actual);
        }
        Ok(())
    }

    /// basedpython: a `var` declaration round-trips — the parser models it as an
    /// annotated assignment over a synthetic marker, so the surface keyword has
    /// to be recovered from the marker's source range rather than printed as an
    /// annotation.
    #[test]
    fn var_declaration_round_trip() -> Result<()> {
        for input in [
            "var a = 1\n",
            "var a: int = 1\n",
            "var a: int\n",
            "private var a = 1\n",
        ] {
            let options = PyFormatOptions::from_extension(Path::new("test.by"));
            let actual = format_module_source(input, options)?.as_code().to_string();
            assert_eq!(input, actual);
        }
        Ok(())
    }

    /// basedpython: the same recovery applies to the other keyword prefixes on
    /// an unannotated assignment.
    #[test]
    fn modifier_assignment_round_trip() -> Result<()> {
        for input in ["override a = 1\n", "final override a = 1\n"] {
            let options = PyFormatOptions::from_extension(Path::new("test.by"));
            let actual = format_module_source(input, options)?.as_code().to_string();
            assert_eq!(input, actual);
        }
        Ok(())
    }

    /// basedpython: an assertion guard's `asserts` keyword lives on the function, not in
    /// its return annotation, so the formatter has to write it back.
    #[test]
    fn asserts_return_round_trip() -> Result<()> {
        for input in [
            "def f(x: int | None) -> asserts x: ...\n",
            "def f(x: int | None) -> asserts not x: ...\n",
            "def f(x: int | None) -> asserts x is int: ...\n",
            "def f(x: int | None) -> asserts x is not None: ...\n",
            "def f(self) -> asserts self.data is not None: ...\n",
            "def f(a: int | None, b: str | None) -> asserts a is int and b: ...\n",
        ] {
            let options = PyFormatOptions::from_extension(Path::new("test.by"));
            let actual = format_module_source(input, options)?.as_code().to_string();
            assert_eq!(input, actual);
        }
        Ok(())
    }

    /// Use this test to debug the formatting of some snipped
    #[ignore]
    #[test]
    fn quick_test() {
        let source = r#"
def hello(): ...

@lambda _, /: _
class A: ...
"#;
        let source_type = PySourceType::Python;

        // Parse the AST.
        let source_path = "code_inline.py";
        let parsed = parse(source, ParseOptions::from(source_type)).unwrap();
        let trivia = TriviaRanges::from(parsed.tokens());
        let options = PyFormatOptions::from_extension(Path::new(source_path));
        let formatted = format_module_ast(&parsed, &trivia, source, options).unwrap();

        // Uncomment the `dbg` to print the IR.
        // Use `dbg_write!(f, []) instead of `write!(f, [])` in your formatting code to print some IR
        // inside of a `Format` implementation
        // use ruff_formatter::FormatContext;
        // dbg!(formatted
        //     .document()
        //     .display(formatted.context().source_code()));
        //
        // dbg!(formatted
        //     .context()
        //     .comments()
        //     .debug(formatted.context().source_code()));

        let printed = formatted.print().unwrap();

        assert_eq!(
            printed.as_code(),
            r"for converter in connection.ops.get_db_converters(
    expression
) + expression.get_db_converters(connection):
    ...
"
        );
    }

    /// Use this test to quickly debug some formatting issue.
    #[ignore]
    #[test]
    fn range_formatting_quick_test() {
        let source = r#"def convert_str(value: str) -> str:  # Trailing comment
    """Return a string as-is."""

<RANGE_START>

    return value  # Trailing comment
<RANGE_END>"#;

        let mut source = source.to_string();

        let start = TextSize::try_from(
            source
                .find("<RANGE_START>")
                .expect("Start marker not found"),
        )
        .unwrap();

        source.replace_range(
            start.to_usize()..start.to_usize() + "<RANGE_START>".len(),
            "",
        );

        let end =
            TextSize::try_from(source.find("<RANGE_END>").expect("End marker not found")).unwrap();

        source.replace_range(end.to_usize()..end.to_usize() + "<RANGE_END>".len(), "");

        let source_type = PySourceType::Python;
        let options = PyFormatOptions::from_source_type(source_type);
        let printed = format_range(&source, TextRange::new(start, end), options).unwrap();

        let mut formatted = source.clone();
        formatted.replace_range(
            std::ops::Range::<usize>::from(printed.source_range()),
            printed.as_code(),
        );

        assert_eq!(
            formatted,
            r#"print ( "format me" )
print("format me")
print("format me")
print ( "format me" )
print ( "format me" )"#
        );
    }

    #[test]
    fn string_processing() {
        use crate::prelude::*;
        use ruff_formatter::{format, format_args, write};

        struct FormatString<'a>(&'a str);

        impl Format<SimpleFormatContext> for FormatString<'_> {
            fn fmt(&self, f: &mut Formatter<SimpleFormatContext>) -> FormatResult<()> {
                let format_str = format_with(|f| {
                    write!(f, [token("\"")])?;

                    let mut words = self.0.split_whitespace().peekable();
                    let mut fill = f.fill();

                    let separator = format_with(|f| {
                        group(&format_args![
                            if_group_breaks(&token("\"")),
                            soft_line_break_or_space(),
                            if_group_breaks(&token("\" "))
                        ])
                        .fmt(f)
                    });

                    while let Some(word) = words.next() {
                        let is_last = words.peek().is_none();
                        let format_word = format_with(|f| {
                            write!(f, [text(word)])?;

                            if is_last {
                                write!(f, [token("\"")])?;
                            }

                            Ok(())
                        });

                        fill.entry(&separator, &format_word);
                    }

                    fill.finish()
                });

                write!(
                    f,
                    [group(&format_args![
                        if_group_breaks(&token("(")),
                        soft_block_indent(&format_str),
                        if_group_breaks(&token(")"))
                    ])]
                )
            }
        }

        // 77 after g group (leading quote)
        let fits =
            r"aaaaaaaaaa bbbbbbbbbb cccccccccc dddddddddd eeeeeeeeee ffffffffff gggggggggg h";
        let breaks =
            r"aaaaaaaaaa bbbbbbbbbb cccccccccc dddddddddd eeeeeeeeee ffffffffff gggggggggg hh";

        let output = format!(
            SimpleFormatContext::default(),
            [FormatString(fits), hard_line_break(), FormatString(breaks)]
        )
        .expect("Formatting to succeed");

        assert_snapshot!(output.print().expect("Printing to succeed").as_code());
    }
}
