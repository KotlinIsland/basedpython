use ruff_diagnostics::{Edit, Fix};
use ruff_python_ast::token::Tokens;
use ruff_python_ast::visitor::{Visitor, walk_stmt};
use ruff_python_ast::{Stmt, StmtImportFrom};
use ruff_text_size::Ranged;

use super::lazy_import::is_type_checking_test;
use super::own_line::statement_separator;
use crate::config::Config;
use ty_python_semantic::{basedpython_typing_added_in, basedpython_warnings_added_in};

/// Rewrites `from typing import X` (and `from warnings import deprecated`) to
/// `from typing_extensions import X` for names not yet in the stdlib at the
/// configured minimum Python version.
pub(crate) struct TypingRedirect<'src> {
    source: &'src str,
    tokens: &'src Tokens,
    config: Config,
    pub(crate) edits: Vec<Fix>,
    /// whether an import that runs was redirected, so `typing_extensions` has to be installed
    pub(crate) runs_redirected: bool,
    /// whether the statement being visited is in the body of an `if TYPE_CHECKING:`, which
    /// never runs
    type_checking_only: bool,
}

impl<'src> TypingRedirect<'src> {
    pub(crate) fn new(source: &'src str, tokens: &'src Tokens, config: Config) -> Self {
        Self {
            source,
            tokens,
            config,
            edits: Vec::new(),
            runs_redirected: false,
            type_checking_only: false,
        }
    }

    fn process_import(&mut self, node: &StmtImportFrom) {
        // Skip relative imports and star imports.
        if node.level > 0 {
            return;
        }

        let Some(module) = &node.module else {
            return;
        };
        let module_str = module.id.as_str();

        let added_in = match module_str {
            "typing" => basedpython_typing_added_in,
            "warnings" => basedpython_warnings_added_in,
            _ => return,
        };

        let mut keep: Vec<String> = Vec::new();
        let mut redirect: Vec<String> = Vec::new();

        for alias in &node.names {
            let name = alias.name.id.as_str();
            let formatted = match &alias.asname {
                Some(asname) => format!("{name} as {}", asname.id.as_str()),
                None => name.to_owned(),
            };

            if let Some(added) = added_in(name) {
                if added > self.config.min_version {
                    redirect.push(formatted);
                } else {
                    keep.push(formatted);
                }
            } else {
                keep.push(formatted);
            }
        }

        if redirect.is_empty() {
            return;
        }
        self.runs_redirected |= !self.type_checking_only;

        let mut parts: Vec<String> = Vec::new();
        if !keep.is_empty() {
            parts.push(format!("from {module_str} import {}", keep.join(", ")));
        }
        parts.push(format!(
            "from typing_extensions import {}",
            redirect.join(", ")
        ));

        let separator = statement_separator(self.source, self.tokens, node.start());
        self.edits.push(Fix::safe_edit(Edit::range_replacement(
            parts.join(&separator),
            node.range(),
        )));
    }
}

impl<'ast> Visitor<'ast> for TypingRedirect<'_> {
    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        if let Stmt::ImportFrom(node) = stmt {
            self.process_import(node);
        }
        if let Stmt::If(node) = stmt
            && is_type_checking_test(&node.test)
        {
            let outer = std::mem::replace(&mut self.type_checking_only, true);
            self.visit_body(&node.body);
            self.type_checking_only = outer;
            for clause in &node.elif_else_clauses {
                self.visit_elif_else_clause(clause);
            }
            return;
        }
        walk_stmt(self, stmt);
    }
}

#[cfg(test)]
mod tests {
    use crate::{Config, transpile};
    use indoc::indoc;

    fn check(input: &str, expected: &str) {
        assert_eq!(
            transpile(input, &Config::test_default()).unwrap(),
            crate::python_passthrough::lazify_expected(expected)
        );
    }

    #[test]
    fn redirects_self_on_310() {
        check(
            "from typing import Self\n",
            "from typing_extensions import Self\n",
        );
    }

    #[test]
    fn keeps_typevar_redirects_self() {
        check(
            "from typing import TypeVar, Self\n",
            indoc! {"
                from typing import TypeVar
                from typing_extensions import Self
            "},
        );
    }

    #[test]
    fn no_redirect_when_already_available() {
        check(
            "from typing import TypeVar, Optional\n",
            "from typing import TypeVar, Optional\n",
        );
    }

    #[test]
    fn redirects_warnings_deprecated() {
        check(
            "from warnings import deprecated\n",
            "from typing_extensions import deprecated\n",
        );
    }

    #[test]
    fn redirects_311_names() {
        check(
            "from typing import Never, LiteralString, Unpack\n",
            "from typing_extensions import Never, LiteralString, Unpack\n",
        );
    }

    /// a target without 3.10's `typing` names imports them from `typing_extensions`, the
    /// `ParamSpec` a polyfilled `**P` declares among them
    #[test]
    fn redirects_310_names_below_it() {
        let config = Config {
            min_version: ruff_python_ast::PythonVersion::PY39,
            ..Config::test_default()
        };
        assert_eq!(
            transpile(
                "from typing import Optional, ParamSpec, Concatenate, TypeAlias, TypeGuard\n",
                &config
            )
            .unwrap(),
            indoc! {"
                from __future__ import annotations
                from typing import Optional
                from typing_extensions import ParamSpec, Concatenate, TypeAlias, TypeGuard
            "}
        );
        let out = transpile("class Deco[**P]:\n    pass\n", &config).unwrap();
        assert!(
            out.contains("from typing_extensions import ParamSpec\n"),
            "got:\n{out}"
        );
    }

    #[test]
    fn redirects_312_override() {
        check(
            "from typing import override\n",
            "from typing_extensions import override\n",
        );
    }

    #[test]
    fn split_import_preserves_indent() {
        // When splitting an indented import (e.g. inside an `if` block) into a
        // kept half and a redirected half, both lines must keep the original
        // indentation, otherwise the second line dedents and breaks parsing.
        check(
            indoc! {"
                import sys
                if sys.version_info >= (3, 14):
                    from typing import TypeVar, Self
            "},
            indoc! {"
                import sys
                if sys.version_info >= (3, 14):
                    from typing import TypeVar
                    from typing_extensions import Self
            "},
        );
    }

    /// both halves stay in the clause, and nothing ahead of the import is written twice
    #[test]
    fn split_import_stays_on_a_line_it_shares() {
        check(
            indoc! {"
                import sys
                if sys.version_info >= (3, 14): from typing import TypeVar, Self
                else: from typing import TypeVar, Self
                print(1); from typing import Optional, Never
            "},
            indoc! {"
                import sys
                if sys.version_info >= (3, 14): from typing import TypeVar; from typing_extensions import Self
                else: from typing import TypeVar; from typing_extensions import Self
                print(1); from typing import Optional; from typing_extensions import Never
            "},
        );
    }

    #[test]
    fn no_redirect_on_matching_version() {
        let config = Config {
            min_version: ruff_python_ast::PythonVersion::PY311,
            ..Config::test_default()
        };
        assert_eq!(
            transpile("from typing import Self\n", &config).unwrap(),
            "from typing import Self\n",
        );
    }

    /// a stub is never imported, so a name it takes from `typing_extensions` is
    /// the checker's to resolve and nothing the built package has to install
    #[test]
    fn a_stub_needs_nothing_installed() {
        let source = "from typing import Self\n";
        let (_, needed) = crate::transpile_with_report(
            source,
            &Config::test_default(),
            crate::PythonVersion::latest_ty(),
        )
        .unwrap();
        assert_eq!(needed.specifiers(), ["typing_extensions>=4.14"]);
        let stub = Config {
            is_stub: true,
            ..Config::test_default()
        };
        let (out, needed) =
            crate::transpile_with_report(source, &stub, crate::PythonVersion::latest_ty()).unwrap();
        assert_eq!(out, "from typing_extensions import Self\n");
        assert!(needed.specifiers().is_empty());
    }

    /// what each lowering that writes an import of `typing_extensions` itself, rather than one
    /// of `typing` this pass redirects, needs installed: the backport below the version whose
    /// standard library has the name, and nothing from that version on
    #[test]
    fn a_lowering_that_imports_typing_extensions_needs_it_installed() {
        use ruff_python_ast::PythonVersion;

        let needs = |source: &str, min_version: PythonVersion, is_stub: bool| {
            let config = Config {
                min_version,
                is_stub,
                ..Config::test_default()
            };
            let (out, needed) =
                crate::transpile_with_report(source, &config, PythonVersion::latest_ty()).unwrap();
            (out, needed.specifiers())
        };
        for (source, last_without, first_with) in [
            (
                "class A[T = int]: ...\n",
                PythonVersion::PY312,
                PythonVersion::PY313,
            ),
            (
                "class A[*Ts = *tuple[int, str]]: ...\n",
                PythonVersion::PY312,
                PythonVersion::PY313,
            ),
            (
                "def f[**P = [int]](fn: (**P) -> int) -> None: ...\n",
                PythonVersion::PY312,
                PythonVersion::PY313,
            ),
            (
                "type A = int | str\n",
                PythonVersion::PY311,
                PythonVersion::PY312,
            ),
            ("sentinel A\n", PythonVersion::PY314, PythonVersion::PY315),
        ] {
            let (out, needed) = needs(source, last_without, false);
            assert!(out.contains("from typing_extensions import"), "{out}");
            assert_eq!(needed, ["typing_extensions>=4.14"], "{source}");

            let (out, needed) = needs(source, last_without, true);
            assert!(needed.is_empty(), "a stub is never imported:\n{out}");

            let (out, needed) = needs(source, first_with, false);
            assert!(!out.contains("typing_extensions"), "{out}");
            assert!(needed.is_empty(), "{source}");
        }
    }

    /// nothing is needed by an output that imports nothing from `typing_extensions` as it runs:
    /// one whose lowering takes every name from `typing`, or whose import is a checker's alone,
    /// whether the lowering wrote that import or redirected the author's
    #[test]
    fn a_lowering_that_runs_without_typing_extensions_needs_nothing_installed() {
        let checker_only = "if TYPE_CHECKING:\n    from typing_extensions import";
        for (source, expected) in [
            ("class A[T]: ...\n", "from typing import TypeVar"),
            ("def f(x: {\"a\": int}) -> None: ...\n", checker_only),
            (
                "from typing import TYPE_CHECKING\nif TYPE_CHECKING:\n    from typing import TypeIs\n",
                checker_only,
            ),
        ] {
            let (out, needed) = needed_on_311(source, false);
            assert!(out.contains(expected), "{out}");
            assert!(needed.is_empty(), "{out}");
        }
    }

    /// the other branch of an `if TYPE_CHECKING:` is the one that runs
    #[test]
    fn a_redirected_import_in_the_else_of_a_type_checking_block_needs_it_installed() {
        let (out, needed) = needed_on_311(
            "from typing import TYPE_CHECKING\nif TYPE_CHECKING:\n    pass\nelse:\n    from typing import TypeIs\n",
            false,
        );
        assert_eq!(needed, ["typing_extensions>=4.14"], "{out}");
    }

    /// a synthesized annotation can name a class of `typing_extensions` in a module that never
    /// imports it. where imports are deferred, the output imports it with the others, which
    /// looks it up as the module starts, and where they are not, only a checker does
    #[test]
    fn a_module_a_synthesized_annotation_names_is_needed_where_it_is_imported_to_run() {
        let source = "import datetime\nlet r = (a=datetime.datetime_CAPI, b=1)\n";

        let (out, needed) = needed_on_311(source, true);
        assert!(
            out.contains("typing_extensions = _lazy_module(\"typing_extensions\")"),
            "{out}"
        );
        assert_eq!(needed, ["typing_extensions>=4.14"], "{out}");

        let (out, needed) = needed_on_311(source, false);
        assert!(
            out.contains("if TYPE_CHECKING:\n    import typing_extensions"),
            "{out}"
        );
        assert!(needed.is_empty(), "{out}");
    }

    /// what `source` is lowered to for python 3.11, and what that needs installed
    fn needed_on_311(source: &str, lazy_imports: bool) -> (String, Vec<&'static str>) {
        let min_version = ruff_python_ast::PythonVersion::PY311;
        let config = Config {
            min_version,
            lazy_imports,
            ..Config::test_default()
        };
        let (out, needed) = crate::transpile_with_report(source, &config, min_version).unwrap();
        (out, needed.specifiers())
    }
}
