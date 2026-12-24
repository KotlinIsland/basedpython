//! Puts a statement that lowers to several statements on a line of its own.
//!
//! python lets simple statements share a line, with the clause they are the body of and with
//! each other:
//!
//! ```text
//! if i == 3: break i
//! ```
//!
//! a lowering that writes more than one statement needs a block to write them in. here
//! `break i` becomes an assignment and a `break`, and a `break` on the line below the `if`
//! is outside it. so this runs ahead of phase 0, and phase 0 reads:
//!
//! ```text
//! if i == 3:
//!     break i
//! ```
//!
//! every statement on the line moves, so the ones that shared it stay in one block.

use ruff_python_ast::helpers::any_over_stmt;
use ruff_python_ast::token::{Token, TokenKind, Tokens};
use ruff_python_ast::visitor::{Visitor, walk_body};
use ruff_python_ast::{Expr, PySourceType, PythonVersion, Stmt, UnaryOp};
use ruff_python_parser::parse_unchecked_source;
use ruff_text_size::{Ranged, TextLen, TextRange, TextSize};

use super::generics::is_native_at;
use super::source_util::line_indent;
use super::statement_expression::is_restructured;
use crate::columns::{self, Runs};
use crate::source_map::{Replacement, line_table};

/// The source with its statements moved, and where each part of it came from.
pub(crate) struct OwnLines {
    pub(crate) output: String,
    /// the line of the source behind each line of the output
    pub(crate) line_map: Vec<Option<u32>>,
    pub(crate) columns: Runs,
}

impl OwnLines {
    /// Moves the statements of `source` that need it. `None` when none does, or when `source` does
    /// not parse, which the rest of the pipeline reports.
    pub(crate) fn separate(source: &str, min_version: PythonVersion) -> Option<Self> {
        let parsed = parse_unchecked_source(source, PySourceType::BasedPython);
        if !parsed.errors().is_empty() {
            return None;
        }
        let mut separator = Separator {
            source,
            tokens: parsed.tokens(),
            min_version,
            moves: Vec::new(),
        };
        separator.visit_body(parsed.suite());
        if separator.moves.is_empty() {
            return None;
        }
        separator.moves.sort_by_key(|(gap, _)| gap.start());
        let edits: Vec<(usize, usize, Replacement)> = separator
            .moves
            .into_iter()
            .map(|(gap, indent)| {
                let (start, end) = (usize::from(gap.start()), usize::from(gap.end()));
                let line_break = format!("\n{indent}");
                (start, end, Replacement::generated(&line_break, end))
            })
            .collect();
        let line_map = line_table(source, &edits);
        let (output, columns) = columns::edited(source, &edits);
        Some(Self {
            output,
            line_map,
            columns,
        })
    }

    /// The source this phase was given, or the one it wrote in its place.
    pub(crate) fn output<'a>(moved: Option<&'a Self>, source: &'a str) -> &'a str {
        moved.map_or(source, |moved| &moved.output)
    }
}

struct Separator<'a> {
    source: &'a str,
    tokens: &'a Tokens,
    min_version: PythonVersion,
    /// what separates a statement from whatever is ahead of it on its line, and the
    /// indentation of the line it moves to
    moves: Vec<(TextRange, String)>,
}

impl<'a> Visitor<'a> for Separator<'a> {
    fn visit_body(&mut self, body: &'a [Stmt]) {
        let tokens = self.tokens;
        for line in body.chunk_by(|_, next| shares_line(tokens, next)) {
            let shared =
                line.len() > 1 || line.first().is_some_and(|stmt| shares_line(tokens, stmt));
            if shared && line.iter().any(|stmt| self.lowers_to_several(stmt)) {
                self.separate(line);
            }
        }

        let properties: Vec<TextRange> = body
            .iter()
            .filter_map(|stmt| stmt.as_function_def_stmt()?.property_construct_range())
            .collect();
        for stmt in body {
            // the lowering of a property writes the statements on an accessor's line as a block
            // itself, and what `get() = x` returns has no line to move to
            if let Stmt::FunctionDef(accessor) = stmt
                && properties
                    .iter()
                    .any(|property| property.contains_range(accessor.range))
                && accessor
                    .body
                    .first()
                    .is_some_and(|first| shares_line(tokens, first))
            {
                walk_body(self, &accessor.body);
            } else {
                self.visit_stmt(stmt);
            }
        }
    }
}

impl Separator<'_> {
    /// Whether a later pass may write `stmt` as more than one statement.
    fn lowers_to_several(&self, stmt: &Stmt) -> bool {
        // a target without type parameters declares each one ahead of the alias
        let declares_type_params = matches!(
            stmt,
            Stmt::TypeAlias(alias) if alias
                .type_params
                .as_ref()
                .is_some_and(|params| !is_native_at(self.min_version, &params.type_params))
        );
        declares_type_params
            || is_restructured(stmt)
            || any_over_stmt(
                stmt,
                |expr| matches!(expr, Expr::UnaryOp(unary) if unary.op == UnaryOp::Propagate),
            )
    }

    /// The indentation of the logical line `offset` is on.
    fn logical_line_indent(&self, offset: TextSize) -> &str {
        let first = line_ahead(self.tokens, offset)
            .last()
            .map_or(offset, Ranged::start);
        // a line may open with a `\`, which is no token, so its first token doesn't say where it
        // starts
        let ahead = self.tokens.partition_point(|token| token.end() <= first);
        let start = self.tokens[..ahead]
            .iter()
            .rfind(|token| !matches!(token.kind(), TokenKind::Indent | TokenKind::Dedent))
            .map_or(TextSize::default(), Ranged::end);
        let line = &self.source[TextRange::new(start, first)];
        &line[..line.len() - line.trim_start().len()]
    }

    /// Gives each of `line`, the statements of one logical line, a line of its own.
    fn separate(&mut self, line: &[Stmt]) {
        let Some(first) = line.first() else {
            return;
        };
        let mut indent = self.logical_line_indent(first.start()).to_owned();
        if shares_line(self.tokens, first) {
            indent.push_str("    ");
        }
        for stmt in line {
            let Some(token) = line_ahead(self.tokens, stmt.start()).next() else {
                continue;
            };
            let start = if token.kind() == TokenKind::Semi {
                let ahead = &self.source[..usize::from(token.start())];
                token.start() - ahead[ahead.trim_end_matches([' ', '\t']).len()..].text_len()
            } else {
                token.end()
            };
            self.moves
                .push((TextRange::new(start, stmt.start()), indent.clone()));
        }
    }
}

/// The tokens ahead of `offset` on its logical line, the nearest first.
fn line_ahead(tokens: &Tokens, offset: TextSize) -> impl Iterator<Item = &Token> {
    // a statement the parser wrote itself may start inside a token
    let ahead = tokens.partition_point(|token| token.end() <= offset);
    tokens[..ahead]
        .iter()
        .rev()
        .filter(|token| !token.kind().is_trivia())
        .take_while(|token| {
            !matches!(
                token.kind(),
                TokenKind::Newline | TokenKind::Indent | TokenKind::Dedent
            )
        })
}

/// Whether anything is ahead of `stmt` on its logical line.
fn shares_line(tokens: &Tokens, stmt: &Stmt) -> bool {
    line_ahead(tokens, stmt.start()).next().is_some()
}

/// What goes between the statements a pass writes in place of the one at `start`: a line of its
/// own for each, or `; ` where that one shares its line, so that they all stay in its block.
pub(crate) fn statement_separator(source: &str, tokens: &Tokens, start: TextSize) -> String {
    if line_ahead(tokens, start).next().is_some() {
        "; ".to_owned()
    } else {
        format!("\n{}", line_indent(source, start))
    }
}

#[cfg(test)]
mod tests {
    use indoc::indoc;

    use super::OwnLines;
    use crate::{Config, PythonVersion, make_in_memory_db, transpile, transpile_typed_with_map};

    /// the body of the function `f` in what `source` transpiles to
    fn body(source: &str) -> String {
        let out = transpile(source, &Config::test_default()).unwrap();
        let (_, function) = out.split_once("def f(").unwrap();
        let (_, body) = function.split_once('\n').unwrap();
        body.split_inclusive('\n')
            .take_while(|line| line.starts_with([' ', '\n']))
            .collect()
    }

    #[track_caller]
    fn check(source: &str, expected: &str) {
        let out = body(source);
        assert!(out.contains(expected), "got:\n{out}");
    }

    #[test]
    fn a_break_value_stays_in_the_clause_it_shares_a_line_with() {
        for (clause, expected) in [
            ("if i == 3: ", "if i == 3:"),
            ("if i == 9: pass\n        elif i == 3: ", "elif i == 3:"),
            ("if i == 9: pass\n        else: ", "else:"),
            ("with open(\"a\"): ", "with open(\"a\"):"),
            (
                "try: pass\n        except ValueError: ",
                "except ValueError:",
            ),
            ("try: pass\n        finally: ", "finally:"),
            ("if (i == 3 and\n                True): ", "True):"),
            ("if i == 3: \\\n            ", "if i == 3:"),
        ] {
            check(
                &format!(
                    "def f() -> object:\n    var i = 0\n    a = while i < 5:\n        i += 1\n        \
                     {clause}break i\n    else: 0\n    return a\n"
                ),
                &format!(
                    "{expected}\n            __by_stmt_expr_0__ = i\n            break\n    else:"
                ),
            );
        }
    }

    #[test]
    fn a_break_value_stays_in_the_case_it_shares_a_line_with() {
        check(
            indoc! {"
                def f(i: int) -> object:
                    a = while True:
                        match i:
                            case 3: break i
                            case _: pass
                    else: 0
                    return a
            "},
            indoc! {"
                |            case 3:
                |                __by_stmt_expr_0__ = i
                |                break
                |            case _: pass
            "}
            .replace('|', "")
            .as_str(),
        );
    }

    #[test]
    fn a_break_value_stays_in_the_loop_it_shares_a_line_with() {
        for header in ["for x in [1, 2]", "while True"] {
            check(
                &format!(
                    "def f() -> object:\n    a = {header}: break 1\n    else: 0\n    return a\n"
                ),
                &format!(
                    "    {header}:\n        __by_stmt_expr_0__ = 1\n        break\n    else: "
                ),
            );
        }
    }

    #[test]
    fn the_statements_that_share_the_line_stay_in_one_block() {
        check(
            indoc! {"
                def f() -> object:
                    var i = 0
                    a = while i < 5:
                        if i == 3: i += 1; break i  # done
                        i += 1
                    else: 0
                    return a
            "},
            "        if i == 3:\n            i += 1\n            __by_stmt_expr_0__ = i\n            break  # done\n        i += 1\n",
        );
    }

    #[test]
    fn an_early_exit_stays_in_the_clause_it_shares_a_line_with() {
        check(
            "def f(c: bool, n: int?) -> int?:\n    var i = 0\n    if c: i = n ?? raise ValueError()\n    return i\n",
            "    if c:\n        __by_stmt_expr_0__ = n\n        if __by_stmt_expr_0__ is None:\n            raise ValueError()\n        i = __by_stmt_expr_0__\n    return i\n",
        );
        check(
            "def f(n: int?) -> object:\n    var i = 0\n    for x in [1, 2]: i = n ?? continue\n    return i\n",
            "    for x in [1, 2]:\n        __by_stmt_expr_0__ = n\n        if __by_stmt_expr_0__ is None:\n            continue\n        i = __by_stmt_expr_0__\n    return i\n",
        );
    }

    #[test]
    fn a_propagated_value_stays_in_the_clause_it_shares_a_line_with() {
        check(
            "def g() -> int?: return 1\n\ndef f(c: bool) -> int?:\n    var i = 0\n    if c: i = 1; i = g()^\n    return i\n",
            "    if c:\n        i = 1\n        __by_prop_0__ = g()\n        if __by_prop_0__ is None: return __by_prop_0__\n        i = __by_prop_0__\n    return i\n",
        );
    }

    #[test]
    fn other_statements_keep_the_line_they_share() {
        assert!(
            OwnLines::separate(
                "def f(c):\n    if c: x = 1; return x\n    x = 2; return x\n",
                PythonVersion::PY39
            )
            .is_none()
        );
    }

    #[test]
    fn a_moved_statement_keeps_its_line() {
        let source = indoc! {"
            def f(c: bool, n: int?) -> int?:
                var i = 0
                if c: i = n ?? raise ValueError()
                return i
        "};
        let (db, file) = make_in_memory_db(source);
        let (output, line_map) =
            transpile_typed_with_map(&db, file, &Config::test_default(), None).unwrap();
        for (line, expected) in [
            ("raise ValueError()", 2),
            ("i = __by_stmt_expr_0__", 2),
            ("return i", 3),
        ] {
            let index = output.lines().position(|out| out.trim() == line).unwrap();
            assert_eq!(line_map[index], Some(expected), "{line}:\n{output}");
        }
    }

    #[test]
    fn a_raise_inside_an_expression_moves_nothing() {
        assert!(
            OwnLines::separate(
                "def f(c):\n    if c: x = 1; g = lambda: raise ValueError()\n",
                PythonVersion::PY39
            )
            .is_none()
        );
    }

    #[test]
    fn a_generic_alias_stays_in_the_clause_it_shares_a_line_with() {
        let source = "def f(c: bool):\n    if c: type A[T] = list[T]; print(A)\n";
        assert!(OwnLines::separate(source, PythonVersion::PY312).is_none());
        let moved = OwnLines::separate(source, PythonVersion::PY311).unwrap();
        assert_eq!(
            moved.output,
            "def f(c: bool):\n    if c:\n        type A[T] = list[T]\n        print(A)\n"
        );
    }

    #[test]
    fn the_indentation_is_that_of_the_logical_line() {
        let moved = OwnLines::separate(
            "def f(n):\n    \\\n  x = 1 ; y = n ?? return 2\n",
            PythonVersion::PY313,
        )
        .unwrap();
        assert_eq!(
            moved.output,
            "def f(n):\n    \\\n  x = 1\n    y = n ?? return 2\n"
        );
    }

    /// the lowering of a property gives the statements on an accessor's line a block itself
    #[test]
    fn an_accessor_keeps_its_line() {
        for accessor in [
            "get() = max(1, raise ValueError())",
            "get(): return self.v ?? raise ValueError()",
        ] {
            let source = format!("class A:\n    v: int? = 3\n    let y: int\n        {accessor}\n");
            assert!(OwnLines::separate(&source, PythonVersion::PY313).is_none());
            transpile(&source, &Config::test_default()).unwrap();
        }
    }
}
