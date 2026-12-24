use ruff_diagnostics::{Edit, Fix};
use ruff_python_ast::token::Tokens;
use ruff_python_ast::visitor::{Visitor, walk_stmt};
use ruff_python_ast::{Stmt, StmtImportFrom};
use ruff_text_size::Ranged;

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
}

impl<'src> TypingRedirect<'src> {
    pub(crate) fn new(source: &'src str, tokens: &'src Tokens, config: Config) -> Self {
        Self {
            source,
            tokens,
            config,
            edits: Vec::new(),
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
        assert_eq!(needed.specifiers(), ["typing_extensions>=4.12"]);
        let stub = Config {
            is_stub: true,
            ..Config::test_default()
        };
        let (out, needed) =
            crate::transpile_with_report(source, &stub, crate::PythonVersion::latest_ty()).unwrap();
        assert_eq!(out, "from typing_extensions import Self\n");
        assert!(needed.specifiers().is_empty());
    }
}
