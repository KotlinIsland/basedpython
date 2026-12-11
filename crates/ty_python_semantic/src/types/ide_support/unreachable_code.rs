use crate::Db;
use crate::reachability::{
    analyze_non_terminal_call, is_range_reachable_reading, is_reachable_reading,
    is_unreachable_in_every_environment,
};
use crate::types::type_read_bool_ops;
use get_size2::GetSize;
use itertools::Itertools;
use ruff_db::parsed::parsed_module;
use ruff_db::source::source_text;
use ruff_python_ast::AnyNodeRef;
use ruff_python_ast::NodeIndex;
use ruff_python_ast::find_node::covering_node;
use ruff_text_size::{Ranged, TextRange};
use std::cell::OnceCell;
use ty_python_core::evaluation_order::ranges_evaluated_after;
use ty_python_core::predicate::PredicateNode;
use ty_python_core::reachability_constraints::ScopedReachabilityConstraintId;
use ty_python_core::semantic_index;
use ty_python_core::{ProgramFile, Truthiness};

#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash, GetSize)]
pub struct UnreachableRange {
    pub range: TextRange,
    pub kind: UnreachableKind,
}

/// Classification for unreachable-code hints.
///
/// `Unconditional` means the code is unreachable regardless of the checked
/// Python version or platform, for example after a terminal statement, or after a
/// call that never returns:
///
/// ```python
/// def test():
///     return True
///     print("unreachable")
/// ```
///
/// `CurrentAnalysis` means the code is unreachable under the current analysis,
/// for example because of the configured Python version:
///
/// ```python
/// import sys
///
/// if sys.version_info <= (3, 10):
///     print("unreachable when checking with Python 3.11+")
/// ```
#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash, Ord, PartialOrd, GetSize)]
pub enum UnreachableKind {
    Unconditional,
    CurrentAnalysis,
}

/// Returns merged unreachable ranges for unnecessary-code hints, sorted by source order.
///
/// Collects all unreachable ranges recorded in each scope's use-def map.
/// `ALWAYS_FALSE` constraints are classified as unconditional; all others are
/// unreachable only under the current analysis.
///
/// A reachable statement can itself be partly unreachable: in `print(exit())` the call to
/// `print` is never made, because its argument never returns. The parts of a statement that
/// Python evaluates after a call that never returns are reported too; see
/// [`ranges_evaluated_after`] for what they are.
///
/// Code is unconditionally unreachable when it is so in every environment: after a `return`, or
/// after a call that never returns, which [`is_unreachable_in_every_environment`] decides. Code
/// that only a version or platform check, `TYPE_CHECKING`, or a condition's type rules out is
/// unreachable under the current analysis.
#[salsa::tracked(returns(deref), heap_size=ruff_memory_usage::heap_size)]
pub fn unreachable_ranges(db: &dyn Db, file: ProgramFile<'_>) -> Box<[UnreachableRange]> {
    let index = semantic_index(db, file);
    let mut unreachable = Vec::new();
    let mut module = None;
    // how a boolean operation was read is known once the whole file is inferred, asked only
    // for a file with a boolean operation, whose operands' reachability asks it first
    let type_read = OnceCell::new();
    let read_as_type = |bool_op: NodeIndex| {
        type_read
            .get_or_init(|| type_read_bool_ops(db, file))
            .binary_search(&bool_op)
            .is_ok()
    };
    for scope_id in index.scope_ids() {
        let file_scope_id = scope_id.file_scope_id(db);
        let use_def = index.use_def_map(db, file_scope_id);

        for predicate in use_def.predicates().iter() {
            // a statement's own call is the last thing it evaluates, so only a call inside a
            // larger expression leaves part of its statement unreachable
            let PredicateNode::IsNonTerminalCall(call) = predicate.node else {
                continue;
            };
            if !call.is_nested(db) || analyze_non_terminal_call(db, call) != Truthiness::AlwaysFalse
            {
                continue;
            }
            let (module, source) = module.get_or_insert_with(|| {
                (
                    parsed_module(db, file.python_file(db)).load(db),
                    source_text(db, file.file(db)),
                )
            });
            let call_range = call.call_expr(db).node_ref(db).node(module).range();
            // a call that is itself never reached leaves nothing more unreachable
            if !is_range_reachable_reading(db, index, file_scope_id, call_range, &read_as_type) {
                continue;
            }
            let Some(statement) = covering_node(module.syntax().into(), call_range)
                .ancestors()
                .find_map(AnyNodeRef::as_stmt_ref)
            else {
                continue;
            };
            unreachable.extend(
                ranges_evaluated_after(statement, call_range, source.as_str(), module.tokens(db))
                    .into_iter()
                    .map(|range| UnreachableRange {
                        range,
                        // the call never returns whatever the environment, as code after it
                        // reads too
                        kind: UnreachableKind::Unconditional,
                    }),
            );
        }

        unreachable.extend(
            use_def
                .range_reachability()
                .filter_map(|(range, constraint)| {
                    (!is_reachable_reading(db, use_def, constraint, &read_as_type)).then_some(
                        UnreachableRange {
                            range,
                            kind: if constraint == ScopedReachabilityConstraintId::ALWAYS_FALSE
                                || is_unreachable_in_every_environment(
                                    db,
                                    use_def,
                                    constraint,
                                    &read_as_type,
                                ) {
                                UnreachableKind::Unconditional
                            } else {
                                UnreachableKind::CurrentAnalysis
                            },
                        },
                    )
                }),
        );
    }

    merge_overlapping_ranges(unreachable)
}

fn merge_overlapping_ranges(mut ranges: Vec<UnreachableRange>) -> Box<[UnreachableRange]> {
    ranges.sort_unstable_by_key(|range| (range.range.start(), range.range.end(), range.kind));

    ranges
        .into_iter()
        .coalesce(|mut previous, range| {
            if range.range.start() < previous.range.end() {
                previous.range = TextRange::new(
                    previous.range.start(),
                    previous.range.end().max(range.range.end()),
                );
                previous.kind = previous.kind.max(range.kind);
                Ok(previous)
            } else {
                Err((previous, range))
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{UnreachableKind, unreachable_ranges};
    use crate::db::tests::{TestDb, TestDbBuilder};
    use insta::assert_snapshot;
    use ruff_db::diagnostic::render::{FullRenderer, Renderer};
    use ruff_db::diagnostic::{
        Annotation, Diagnostic, DiagnosticId, DisplayDiagnosticConfig, ProgramIdentity, Severity,
    };
    use ruff_db::files::{FileRange, system_path_to_file};
    use ruff_python_ast::PythonVersion;
    use ruff_python_trivia::textwrap::dedent;
    use ty_python_core::ProgramFile;
    use ty_python_core::platform::PythonPlatform;

    const TEST_PATH: &str = "/src/main.py";

    struct UnreachableTest {
        path: &'static str,
        python_version: Option<PythonVersion>,
        python_platform: Option<PythonPlatform>,
    }

    impl UnreachableTest {
        fn new() -> Self {
            Self {
                path: TEST_PATH,
                python_version: None,
                python_platform: None,
            }
        }

        fn basedpython() -> Self {
            Self {
                path: "/src/main.by",
                ..Self::new()
            }
        }

        fn with_python_version(&mut self, version: PythonVersion) -> &mut Self {
            self.python_version = Some(version);
            self
        }

        fn with_python_platform(&mut self, platform: PythonPlatform) -> &mut Self {
            self.python_platform = Some(platform);
            self
        }

        fn render(&self, source: &str) -> anyhow::Result<String> {
            let mut db = TestDbBuilder::new();

            if let Some(version) = self.python_version {
                db = db.with_python_version(version);
            }

            if let Some(platform) = self.python_platform.clone() {
                db = db.with_python_platform(platform);
            }

            let source = dedent(source);
            let db = db.with_file(self.path, &source).build()?;
            Ok(render_unreachable_diagnostics(&db, self.path))
        }
    }

    fn render_unreachable_diagnostics(db: &TestDb, path: &str) -> String {
        let file = system_path_to_file(db, path).unwrap();
        let diagnostics = unreachable_ranges(
            db,
            ProgramFile::new(db, file, db.program_environment().program(db)),
        )
        .iter()
        .map(|range| {
            let mut diagnostic = Diagnostic::new(
                DiagnosticId::lint("unreachable-code"),
                Severity::Info,
                match range.kind {
                    UnreachableKind::Unconditional => "Code is always unreachable",
                    UnreachableKind::CurrentAnalysis => "Code is unreachable",
                },
            );
            diagnostic.annotate(Annotation::primary(
                FileRange::new(file, range.range).into(),
            ));
            diagnostic
        })
        .collect::<Vec<_>>();

        FullRenderer::new(
            db,
            &DisplayDiagnosticConfig::new(ProgramIdentity::BASEDPYTHON).context(0),
        )
        .display(&diagnostics)
        .to_string()
        .replace('\\', "/")
    }

    #[test]
    fn reports_statement_after_return() -> anyhow::Result<()> {
        let source = r#"
            def f():
                return 1
                print("dead")
            "#;

        assert_snapshot!(UnreachableTest::new().render(source)?, @r#"
        info[unreachable-code]: Code is always unreachable
         --> src/main.py:4:5
          |
        4 |     print("dead")
          |     ^^^^^^^^^^^^^
        "#);
        Ok(())
    }

    #[test]
    fn keeps_reachable_code_before_return_out_of_results() -> anyhow::Result<()> {
        let source = r#"
            def f():
                x = 1
                return x
                print("dead")
            "#;

        assert_snapshot!(UnreachableTest::new().render(source)?, @r#"
        info[unreachable-code]: Code is always unreachable
         --> src/main.py:5:5
          |
        5 |     print("dead")
          |     ^^^^^^^^^^^^^
        "#);
        Ok(())
    }

    #[test]
    fn keeps_reachable_code_after_unreachable_statement_out_of_results() -> anyhow::Result<()> {
        let source = r#"
            def f(value: int):
                x = 1

                if value == x:
                    return x
                    print("dead")

                print("not dead")
                return value
            "#;

        assert_snapshot!(UnreachableTest::new().render(source)?, @r#"
        info[unreachable-code]: Code is always unreachable
         --> src/main.py:7:9
          |
        7 |         print("dead")
          |         ^^^^^^^^^^^^^
        "#);
        Ok(())
    }

    #[test]
    fn merges_consecutive_unreachable_statements() -> anyhow::Result<()> {
        let source = r#"
            def f():
                return 1
                print("dead")
                print("still dead")
            "#;

        assert_snapshot!(UnreachableTest::new().render(source)?, @r#"
        info[unreachable-code]: Code is always unreachable
         --> src/main.py:4:5
          |
        4 | /     print("dead")
        5 | |     print("still dead")
          | |_______________________^
        "#);
        Ok(())
    }

    #[test]
    fn reports_statement_after_raise() -> anyhow::Result<()> {
        let source = r#"
            def f():
                raise RuntimeError()
                print("dead")
            "#;

        assert_snapshot!(UnreachableTest::new().render(source)?, @r#"
        info[unreachable-code]: Code is always unreachable
         --> src/main.py:4:5
          |
        4 |     print("dead")
          |     ^^^^^^^^^^^^^
        "#);
        Ok(())
    }

    #[test]
    fn reports_statement_after_raise_inside_try() -> anyhow::Result<()> {
        let source = r#"
            def f():
                try:
                    raise ValueError()
                    print("dead")
                except ValueError:
                    pass
            "#;

        assert_snapshot!(UnreachableTest::new().render(source)?, @r#"
        info[unreachable-code]: Code is always unreachable
         --> src/main.py:5:9
          |
        5 |         print("dead")
          |         ^^^^^^^^^^^^^
        "#);
        Ok(())
    }

    #[test]
    fn reports_statement_after_assert_false() -> anyhow::Result<()> {
        let source = r#"
            def f():
                assert False
                print("dead")
            "#;

        assert_snapshot!(UnreachableTest::new().render(source)?, @r#"
        info[unreachable-code]: Code is always unreachable
         --> src/main.py:4:5
          |
        4 |     print("dead")
          |     ^^^^^^^^^^^^^
        "#);
        Ok(())
    }

    #[test]
    fn reports_statement_after_break() -> anyhow::Result<()> {
        let source = r#"
            def f():
                while True:
                    break
                    print("dead")
            "#;

        assert_snapshot!(UnreachableTest::new().render(source)?, @r#"
        info[unreachable-code]: Code is always unreachable
         --> src/main.py:5:9
          |
        5 |         print("dead")
          |         ^^^^^^^^^^^^^
        "#);
        Ok(())
    }

    #[test]
    fn reports_statement_after_continue() -> anyhow::Result<()> {
        let source = r#"
            def f():
                for _ in range(1):
                    continue
                    print("dead")
            "#;

        assert_snapshot!(UnreachableTest::new().render(source)?, @r#"
        info[unreachable-code]: Code is always unreachable
         --> src/main.py:5:9
          |
        5 |         print("dead")
          |         ^^^^^^^^^^^^^
        "#);
        Ok(())
    }

    #[test]
    fn reports_statement_after_infinite_loop() -> anyhow::Result<()> {
        let source = r#"
            def f():
                while True:
                    pass
                print("dead")
            "#;

        assert_snapshot!(UnreachableTest::new().render(source)?, @r#"
        info[unreachable-code]: Code is always unreachable
         --> src/main.py:5:5
          |
        5 |     print("dead")
          |     ^^^^^^^^^^^^^
        "#);
        Ok(())
    }

    #[test]
    fn reports_false_branch_statement() -> anyhow::Result<()> {
        let source = r#"
            if False:
                print("dead")
            "#;

        assert_snapshot!(UnreachableTest::new().render(source)?, @r#"
        info[unreachable-code]: Code is always unreachable
         --> src/main.py:3:5
          |
        3 |     print("dead")
          |     ^^^^^^^^^^^^^
        "#);
        Ok(())
    }

    #[test]
    fn reports_impossible_typed_dict_key_membership() -> anyhow::Result<()> {
        let source = r#"
            from typing_extensions import TypedDict

            class Items(TypedDict, closed=True):
                present: int

            def f(items: Items) -> None:
                if "missing" in items:
                    print("missing")
                if "present" not in items:
                    print("present")
            "#;

        let diagnostics = UnreachableTest::new().render(source)?;
        assert_eq!(diagnostics.matches("Code is unreachable").count(), 2);
        assert!(diagnostics.contains("print(\"missing\")"));
        assert!(diagnostics.contains("print(\"present\")"));
        Ok(())
    }

    #[test]
    fn reports_statically_empty_loop_bodies() -> anyhow::Result<()> {
        let source = r#"
            while False:
                print("dead")

            for _ in ():
                print("also dead")
            "#;

        assert_snapshot!(UnreachableTest::new().render(source)?, @r#"
        info[unreachable-code]: Code is always unreachable
         --> src/main.py:3:5
          |
        3 |     print("dead")
          |     ^^^^^^^^^^^^^

        info[unreachable-code]: Code is always unreachable
         --> src/main.py:6:5
          |
        6 |     print("also dead")
          |     ^^^^^^^^^^^^^^^^^^
        "#);
        Ok(())
    }

    #[test]
    fn reports_false_branch_from_statically_known_arithmetic() -> anyhow::Result<()> {
        let source = r#"
            if 2 + 3 > 10:
                print("dead")
            "#;

        assert_snapshot!(UnreachableTest::new().render(source)?, @r#"
        info[unreachable-code]: Code is unreachable
         --> src/main.py:3:5
          |
        3 |     print("dead")
          |     ^^^^^^^^^^^^^
        "#);
        Ok(())
    }

    #[test]
    fn reports_else_branch_after_true_condition() -> anyhow::Result<()> {
        let source = r#"
            if True:
                pass
            else:
                print("dead")
            "#;

        assert_snapshot!(UnreachableTest::new().render(source)?, @r#"
        info[unreachable-code]: Code is always unreachable
         --> src/main.py:5:5
          |
        5 |     print("dead")
          |     ^^^^^^^^^^^^^
        "#);
        Ok(())
    }

    #[test]
    fn reports_statement_in_unreachable_elif_branch() -> anyhow::Result<()> {
        let source = r#"
            if True:
                pass
            elif False:
                print("dead")
            "#;

        assert_snapshot!(UnreachableTest::new().render(source)?, @r#"
        info[unreachable-code]: Code is always unreachable
         --> src/main.py:5:5
          |
        5 |     print("dead")
          |     ^^^^^^^^^^^^^
        "#);
        Ok(())
    }

    #[test]
    fn reports_statement_after_chained_always_taken_terminating_branch() -> anyhow::Result<()> {
        let source = r#"
            def f():
                if False:
                    return
                elif True:
                    return
                else:
                    pass
                print("dead")
            "#;

        assert_snapshot!(UnreachableTest::new().render(source)?, @r#"
        info[unreachable-code]: Code is always unreachable
         --> src/main.py:4:9
          |
        4 |         return
          |         ^^^^^^

        info[unreachable-code]: Code is always unreachable
         --> src/main.py:8:9
          |
        8 | /         pass
        9 | |     print("dead")
          | |_________________^
        "#);
        Ok(())
    }

    #[test]
    fn reports_statement_after_always_taken_terminating_branch() -> anyhow::Result<()> {
        let source = r#"
            def f():
                if True:
                    return
                print("dead")
            "#;

        assert_snapshot!(UnreachableTest::new().render(source)?, @r#"
        info[unreachable-code]: Code is always unreachable
         --> src/main.py:5:5
          |
        5 |     print("dead")
          |     ^^^^^^^^^^^^^
        "#);
        Ok(())
    }

    #[test]
    fn reports_unreachable_ternary_branch() -> anyhow::Result<()> {
        let source = r#"
            x = "yes" if True else "no"
            "#;

        assert_snapshot!(UnreachableTest::new().render(source)?, @r#"
        info[unreachable-code]: Code is always unreachable
         --> src/main.py:2:24
          |
        2 | x = "yes" if True else "no"
          |                        ^^^^
        "#);
        Ok(())
    }

    #[test]
    fn keeps_separate_unreachable_regions_separate() -> anyhow::Result<()> {
        let source = r#"
            if False:
                x = 1

            if False:
                y = 2
            "#;

        assert_snapshot!(UnreachableTest::new().render(source)?, @r"
        info[unreachable-code]: Code is always unreachable
         --> src/main.py:3:5
          |
        3 |     x = 1
          |     ^^^^^

        info[unreachable-code]: Code is always unreachable
         --> src/main.py:6:5
          |
        6 |     y = 2
          |     ^^^^^
        ");
        Ok(())
    }

    #[test]
    fn merges_unreachable_scope_range_into_enclosing_block() -> anyhow::Result<()> {
        let source = r#"
            if False:
                x = lambda: 1
            "#;

        assert_snapshot!(UnreachableTest::new().render(source)?, @r"
        info[unreachable-code]: Code is always unreachable
         --> src/main.py:3:5
          |
        3 |     x = lambda: 1
          |     ^^^^^^^^^^^^^
        ");
        Ok(())
    }

    #[test]
    fn reports_unreachable_function_definition() -> anyhow::Result<()> {
        let source = r#"
            if False:
                def f():
                    pass
            "#;

        assert_snapshot!(UnreachableTest::new().render(source)?, @r"
        info[unreachable-code]: Code is always unreachable
         --> src/main.py:3:5
          |
        3 | /     def f():
        4 | |         pass
          | |____________^
        ");
        Ok(())
    }

    #[test]
    fn reports_unreachable_class_definition() -> anyhow::Result<()> {
        let source = r#"
            if False:
                class Foo:
                    pass
            "#;

        assert_snapshot!(UnreachableTest::new().render(source)?, @r"
        info[unreachable-code]: Code is always unreachable
         --> src/main.py:3:5
          |
        3 | /     class Foo:
        4 | |         pass
          | |____________^
        ");
        Ok(())
    }

    #[test]
    fn merges_unreachable_comprehension_scope_into_enclosing_block() -> anyhow::Result<()> {
        let source = r#"
            if False:
                x = [i for i in range(10)]
            "#;

        assert_snapshot!(UnreachableTest::new().render(source)?, @r"
        info[unreachable-code]: Code is always unreachable
         --> src/main.py:3:5
          |
        3 |     x = [i for i in range(10)]
          |     ^^^^^^^^^^^^^^^^^^^^^^^^^^
        ");
        Ok(())
    }

    #[test]
    fn merges_unreachable_other_comprehension_scopes_into_enclosing_blocks() -> anyhow::Result<()> {
        let source = r#"
            if False:
                x = {k: v for k, v in {}.items()}

            if False:
                y = {i for i in range(10)}

            if False:
                z = (i for i in range(10))
            "#;

        assert_snapshot!(UnreachableTest::new().render(source)?, @r"
        info[unreachable-code]: Code is always unreachable
         --> src/main.py:3:5
          |
        3 |     x = {k: v for k, v in {}.items()}
          |     ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^

        info[unreachable-code]: Code is always unreachable
         --> src/main.py:6:5
          |
        6 |     y = {i for i in range(10)}
          |     ^^^^^^^^^^^^^^^^^^^^^^^^^^

        info[unreachable-code]: Code is always unreachable
         --> src/main.py:9:5
          |
        9 |     z = (i for i in range(10))
          |     ^^^^^^^^^^^^^^^^^^^^^^^^^^
        ");
        Ok(())
    }

    #[test]
    fn reports_unreachable_type_alias() -> anyhow::Result<()> {
        let source = r#"
            if False:
                type Alias[T] = list[T]
            "#;

        let mut test = UnreachableTest::new();
        test.with_python_version(PythonVersion::PY312);

        assert_snapshot!(test.render(source)?, @r"
        info[unreachable-code]: Code is always unreachable
         --> src/main.py:3:5
          |
        3 |     type Alias[T] = list[T]
          |     ^^^^^^^^^^^^^^^^^^^^^^^
        ");
        Ok(())
    }

    #[test]
    fn reports_version_guarded_branch_as_current_analysis_unreachable() -> anyhow::Result<()> {
        let source = r#"
            import sys

            if sys.version_info >= (3, 11):
                from typing import Self
            "#;

        let mut test = UnreachableTest::new();
        test.with_python_version(PythonVersion::PY310);

        assert_snapshot!(test.render(source)?, @r"
        info[unreachable-code]: Code is unreachable
         --> src/main.py:5:5
          |
        5 |     from typing import Self
          |     ^^^^^^^^^^^^^^^^^^^^^^^
        ");
        Ok(())
    }

    #[test]
    fn reports_platform_guarded_branch_as_current_analysis_unreachable() -> anyhow::Result<()> {
        let source = r#"
            import sys

            if sys.platform == "win32":
                import winreg
            "#;

        let mut test = UnreachableTest::new();
        test.with_python_platform(PythonPlatform::Identifier("linux".to_string()));

        assert_snapshot!(test.render(source)?, @r"
        info[unreachable-code]: Code is unreachable
         --> src/main.py:5:5
          |
        5 |     import winreg
          |     ^^^^^^^^^^^^^
        ");
        Ok(())
    }

    #[test]
    fn reports_noreturn_tail_as_always_unreachable() -> anyhow::Result<()> {
        let source = r#"
            from typing_extensions import NoReturn

            def fail() -> NoReturn:
                raise RuntimeError()

            def f():
                fail()
                print("dead")
            "#;

        assert_snapshot!(UnreachableTest::new().render(source)?, @r#"
        info[unreachable-code]: Code is always unreachable
         --> src/main.py:9:5
          |
        9 |     print("dead")
          |     ^^^^^^^^^^^^^
        "#);
        Ok(())
    }

    #[test]
    fn does_not_report_conditional_noreturn_tail_as_unreachable() -> anyhow::Result<()> {
        let source = r#"
            from typing_extensions import NoReturn

            def fail() -> NoReturn:
                raise RuntimeError()

            def f(x: bool):
                if x:
                    fail()
                print("reachable")
            "#;

        assert_snapshot!(UnreachableTest::new().render(source)?, @"");
        Ok(())
    }

    // The merged span includes `if False:` (CurrentAnalysis) which dominates `x = lambda: 1`
    // (Unconditional), so the whole range is conservatively classified as CurrentAnalysis.
    // TODO: if we ever report sub-ranges separately, the inner range could be Unconditional.
    #[test]
    fn merges_overlapping_ranges_of_different_kinds() -> anyhow::Result<()> {
        let source = r#"
            import sys

            if sys.version_info >= (3, 11):
                if False:
                    x = lambda: 1
            "#;

        let mut test = UnreachableTest::new();
        test.with_python_version(PythonVersion::PY310);

        assert_snapshot!(test.render(source)?, @r"
        info[unreachable-code]: Code is unreachable
         --> src/main.py:5:5
          |
        5 | /     if False:
        6 | |         x = lambda: 1
          | |_____________________^
        ");
        Ok(())
    }

    #[test]
    fn does_not_report_type_checking_block_as_unreachable() -> anyhow::Result<()> {
        let source = r#"
            from typing import TYPE_CHECKING

            if TYPE_CHECKING:
                import expensive_module
            "#;

        assert_snapshot!(UnreachableTest::new().render(source)?, @"");
        Ok(())
    }

    #[test]
    fn reports_a_call_whose_argument_never_returns_and_the_code_after_it() -> anyhow::Result<()> {
        let source = r#"
            def f():
                print(exit())
                return
                print(1)
            "#;

        assert_snapshot!(UnreachableTest::new().render(source)?, @"
        info[unreachable-code]: Code is always unreachable
         --> src/main.py:3:5
          |
        3 |     print(exit())
          |     ^^^^^^

        info[unreachable-code]: Code is always unreachable
         --> src/main.py:3:17
          |
        3 |     print(exit())
          |                 ^

        info[unreachable-code]: Code is always unreachable
         --> src/main.py:4:5
          |
        4 |     return
          |     ^^^^^^

        info[unreachable-code]: Code is always unreachable
         --> src/main.py:5:5
          |
        5 |     print(1)
          |     ^^^^^^^^
        ");
        Ok(())
    }

    #[test]
    fn reports_what_a_statement_evaluates_after_a_call_that_never_returns() -> anyhow::Result<()> {
        let source = r#"
            def f(a: int, b: int):
                x = a + exit() + b

            def g(a):
                g(a, exit(), a)

            def h():
                return [y for y in exit()]
            "#;

        assert_snapshot!(UnreachableTest::new().render(source)?, @"
        info[unreachable-code]: Code is always unreachable
         --> src/main.py:3:5
          |
        3 |     x = a + exit() + b
          |     ^^^

        info[unreachable-code]: Code is always unreachable
         --> src/main.py:3:11
          |
        3 |     x = a + exit() + b
          |           ^

        info[unreachable-code]: Code is always unreachable
         --> src/main.py:3:20
          |
        3 |     x = a + exit() + b
          |                    ^^^

        info[unreachable-code]: Code is always unreachable
         --> src/main.py:6:5
          |
        6 |     g(a, exit(), a)
          |     ^^

        info[unreachable-code]: Code is always unreachable
         --> src/main.py:6:8
          |
        6 |     g(a, exit(), a)
          |        ^

        info[unreachable-code]: Code is always unreachable
         --> src/main.py:6:16
          |
        6 |     g(a, exit(), a)
          |                ^^^^

        info[unreachable-code]: Code is always unreachable
         --> src/main.py:9:5
          |
        9 |     return [y for y in exit()]
          |     ^^^^^^

        info[unreachable-code]: Code is always unreachable
         --> src/main.py:9:12
          |
        9 |     return [y for y in exit()]
          |            ^^^^^^^^^^^

        info[unreachable-code]: Code is always unreachable
         --> src/main.py:9:30
          |
        9 |     return [y for y in exit()]
          |                              ^
        ");
        Ok(())
    }

    #[test]
    fn does_not_report_what_may_still_run() -> anyhow::Result<()> {
        let source = r#"
            def f(a: int):
                a or exit()
                g = lambda: exit()
                x = a if a else exit()
                return a
            "#;

        assert_snapshot!(UnreachableTest::new().render(source)?, @"");
        Ok(())
    }

    #[test]
    fn does_not_report_an_operand_of_a_union_or_intersection_type() -> anyhow::Result<()> {
        let source = r#"
            from typing import TypeAlias

            a: 1 or 2
            b: None and int
            def f(x: list[0 or 2]) -> 1 or 2: ...
            type X = True or False
            y = list[1 or 2]()
            Y: TypeAlias = 1 or 2
            "#;

        assert_snapshot!(UnreachableTest::basedpython().render(source)?, @"");
        Ok(())
    }

    #[test]
    fn reports_the_operand_a_basedpython_short_circuit_skips() -> anyhow::Result<()> {
        let source = r#"
            from typing import Annotated

            x = 1 or 2
            a: 1 or Annotated[int, 0 and print()]
            "#;

        assert_snapshot!(UnreachableTest::basedpython().render(source)?, @"
        info[unreachable-code]: Code is always unreachable
         --> src/main.by:4:10
          |
        4 | x = 1 or 2
          |          ^

        info[unreachable-code]: Code is always unreachable
         --> src/main.by:5:30
          |
        5 | a: 1 or Annotated[int, 0 and print()]
          |                              ^^^^^^^
        ");
        Ok(())
    }
}
