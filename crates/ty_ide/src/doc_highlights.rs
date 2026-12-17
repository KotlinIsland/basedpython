use crate::goto::find_goto_target;
use crate::references::{ReferencesMode, references};
use crate::syntax_outline::keyword_family;
use crate::{Db, ReferenceKind, ReferenceTarget};
use ruff_text_size::TextSize;
use ty_python_core::ProgramFile;
use ty_python_semantic::SemanticModel;

/// Find all document highlights for a symbol at the given position.
/// Document highlights are limited to the current file only.
///
/// On a keyword, the highlights are the keywords that belong with it — see `keyword_family`.
pub fn document_highlights(
    db: &dyn Db,
    file: ProgramFile<'_>,
    offset: TextSize,
) -> Option<Vec<ReferenceTarget>> {
    // A keyword is not a symbol, but it has occurrences that belong together — the `elif`s and
    // `else` of an `if`, the `return`s of a `def` — and those are what an editor lights up for it.
    if let Some(family) = keyword_family(db, file.python_file(db), offset) {
        let target_file = file.file(db);
        return Some(
            family
                .into_iter()
                .map(|range| ReferenceTarget::new(target_file, range, ReferenceKind::Other))
                .collect(),
        );
    }

    let parsed = ruff_db::parsed::parsed_module(db, file.python_file(db));
    let module = parsed.load(db);
    let model = SemanticModel::new(db, file);

    // Get the definitions for the symbol at the cursor position
    let goto_target = find_goto_target(&model, &module, offset)?;

    // Use DocumentHighlights mode which limits search to current file only
    references(db, file, &goto_target, ReferencesMode::DocumentHighlights)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{CursorTest, IntoDiagnostic, cursor_test};
    use insta::assert_snapshot;
    use ruff_db::diagnostic::{Annotation, Diagnostic, DiagnosticId, LintName, Severity, Span};
    use ruff_db::files::FileRange;
    use ruff_text_size::Ranged;

    impl CursorTest {
        fn document_highlights(&self) -> String {
            let Some(highlight_results) = document_highlights(
                &self.db,
                self.program_file(self.cursor.file),
                self.cursor.offset,
            ) else {
                return "No highlights found".to_string();
            };

            if highlight_results.is_empty() {
                return "No highlights found".to_string();
            }

            self.render_diagnostics(highlight_results.into_iter().enumerate().map(
                |(i, highlight_item)| -> HighlightResult {
                    HighlightResult {
                        index: i,
                        file_range: FileRange::new(highlight_item.file(), highlight_item.range()),
                        kind: highlight_item.kind(),
                    }
                },
            ))
        }
    }

    #[test]
    fn relative_imported_submodule_highlights() {
        let test = CursorTest::builder()
            .source(
                "mypackage/__init__.py",
                "from . import module_a\nx = module_a<CURSOR>",
            )
            .source("mypackage/module_a.py", "class Test: ...")
            .build();

        assert_snapshot!(test.document_highlights(), @"
        info[document_highlights]: Highlight 1 (Other)
         --> mypackage/__init__.py:1:15
          |
        1 | from . import module_a
          |               ^^^^^^^^

        info[document_highlights]: Highlight 2 (Read)
         --> mypackage/__init__.py:2:5
          |
        2 | x = module_a
          |     ^^^^^^^^
        ");
    }

    /// the reads of one setting off `django.conf.settings` in a file are highlighted together
    #[test]
    fn django_setting_read_highlights() {
        let test = crate::tests::django_settings_test(&[
            ("project/settings.py", "DEBUG = True\n"),
            (
                "project/views.py",
                "from django.conf import settings\n\
                 \n\
                 def debug():\n\
                 \x20   if settings.DEB<CURSOR>UG:\n\
                 \x20       return settings.DEBUG, settings.USE_TZ\n",
            ),
        ])
        .build();

        assert_snapshot!(test.document_highlights(), @"
        info[document_highlights]: Highlight 1 (Read)
         --> src/project/views.py:4:17
          |
        4 |     if settings.DEBUG:
          |                 ^^^^^

        info[document_highlights]: Highlight 2 (Read)
         --> src/project/views.py:5:25
          |
        5 |         return settings.DEBUG, settings.USE_TZ
          |                         ^^^^^
        ");
    }

    struct HighlightResult {
        index: usize,
        file_range: FileRange,
        kind: crate::ReferenceKind,
    }

    impl IntoDiagnostic for HighlightResult {
        fn into_diagnostic(self) -> Diagnostic {
            let kind_str = match self.kind {
                crate::ReferenceKind::Read => "Read",
                crate::ReferenceKind::Write => "Write",
                crate::ReferenceKind::Other => "Other",
            };
            let mut main = Diagnostic::new(
                DiagnosticId::Lint(LintName::of("document_highlights")),
                Severity::Info,
                format!("Highlight {} ({})", self.index + 1, kind_str),
            );
            main.annotate(Annotation::primary(
                Span::from(self.file_range.file()).with_range(self.file_range.range()),
            ));

            main
        }
    }

    #[test]
    fn test_local_variable_highlights() {
        let test = cursor_test(
            "
def calculate_sum():
    <CURSOR>value = 10
    doubled = value * 2
    result = value + doubled
    return value
",
        );

        assert_snapshot!(test.document_highlights(), @"
        info[document_highlights]: Highlight 1 (Write)
         --> main.py:3:5
          |
        3 |     value = 10
          |     ^^^^^

        info[document_highlights]: Highlight 2 (Read)
         --> main.py:4:15
          |
        4 |     doubled = value * 2
          |               ^^^^^

        info[document_highlights]: Highlight 3 (Read)
         --> main.py:5:14
          |
        5 |     result = value + doubled
          |              ^^^^^

        info[document_highlights]: Highlight 4 (Read)
         --> main.py:6:12
          |
        6 |     return value
          |            ^^^^^
        ");
    }

    #[test]
    fn test_parameter_highlights() {
        let test = cursor_test(
            "
def process_data(<CURSOR>data):
    if data:
        processed = data.upper()
        return processed
    return data
",
        );

        assert_snapshot!(test.document_highlights(), @"
        info[document_highlights]: Highlight 1 (Other)
         --> main.py:2:18
          |
        2 | def process_data(data):
          |                  ^^^^

        info[document_highlights]: Highlight 2 (Read)
         --> main.py:3:8
          |
        3 |     if data:
          |        ^^^^

        info[document_highlights]: Highlight 3 (Read)
         --> main.py:4:21
          |
        4 |         processed = data.upper()
          |                     ^^^^

        info[document_highlights]: Highlight 4 (Read)
         --> main.py:6:12
          |
        6 |     return data
          |            ^^^^
        ");
    }

    #[test]
    fn test_class_name_highlights() {
        let test = cursor_test(
            "
class <CURSOR>Calculator:
    def __init__(self):
        self.name = 'Calculator'

calc = Calculator()
",
        );

        assert_snapshot!(test.document_highlights(), @"
        info[document_highlights]: Highlight 1 (Other)
         --> main.py:2:7
          |
        2 | class Calculator:
          |       ^^^^^^^^^^

        info[document_highlights]: Highlight 2 (Read)
         --> main.py:6:8
          |
        6 | calc = Calculator()
          |        ^^^^^^^^^^
        ");
    }

    #[test]
    fn test_no_highlights_for_unknown_symbol() {
        let test = cursor_test(
            "
def test():
    # Cursor on a position with no symbol
    <CURSOR>
",
        );

        assert_snapshot!(test.document_highlights(), @"No highlights found");
    }

    // TODO: Should only highlight the last use and the last declaration
    #[test]
    fn redeclarations() {
        let test = CursorTest::builder()
            .source(
                "main.py",
                r#"
                a: str = "test"

                a: int = 10

                print(a<CURSOR>)
                "#,
            )
            .build();

        assert_snapshot!(test.document_highlights(), @r#"
        info[document_highlights]: Highlight 1 (Write)
         --> main.py:2:1
          |
        2 | a: str = "test"
          | ^

        info[document_highlights]: Highlight 2 (Write)
         --> main.py:4:1
          |
        4 | a: int = 10
          | ^

        info[document_highlights]: Highlight 3 (Read)
         --> main.py:6:7
          |
        6 | print(a)
          |       ^
        "#);
    }
}
