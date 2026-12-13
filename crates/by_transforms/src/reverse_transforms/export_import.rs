//! reverse of `crate::transforms::export_import`:
//!   `from x import a as a, b as b` → `from x export a, b`
//!   `from x import *`             → `from x export *`
//!
//! a star import of a python module with no `__all__` binds what the module's own star imports
//! bound, where a basedpython module exports what its star exports bind, so the `.by` writes
//! each star import as the star export it is. a stub's star import re-exports what it binds, as
//! the typing spec reads one, and is written as a star export too. a module with an `__all__`
//! of its own exports what that lists, and its star imports are left as they are
//!
//! a python module with no `__all__` exports every module it imports as well, which a
//! basedpython module leaves out: the `.by` re-exports only what the python spelled as a
//! re-export
//!
//! only fires when *every* alias in the statement uses the redundant-alias
//! spelling. a mixed statement (`from x import a as a, b`) has no single-keyword
//! basedpython form, and splitting it in two would strand the statement's
//! comments, so it is left alone — a missed rewrite is a no-op, a wrong one
//! changes what the module re-exports

use ruff_diagnostics::{Edit, Fix};
use ruff_python_ast::visitor::{Visitor, walk_stmt};
use ruff_python_ast::{Alias, Stmt, StmtImportFrom};
use ruff_text_size::{Ranged, TextRange};

use crate::transforms::source_util::from_import_keyword_range;

pub(crate) struct ExportImportReverse<'src> {
    source: &'src str,
    /// whether a star import of the module re-exports what its own star imports bind: it is a
    /// stub, or binds no `__all__` of its own
    star_imports_re_export: bool,
    pub(crate) edits: Vec<Fix>,
}

impl<'src> ExportImportReverse<'src> {
    pub(crate) fn new(source: &'src str, is_stub: bool, binds_dunder_all: bool) -> Self {
        Self {
            source,
            star_imports_re_export: is_stub || !binds_dunder_all,
            edits: Vec::new(),
        }
    }

    fn rewrite(&mut self, import: &StmtImportFrom) {
        let is_star = matches!(&*import.names, [alias] if alias.name.id == "*");
        if is_star {
            if self.star_imports_re_export
                && let Some(keyword) = from_import_keyword_range(self.source, import)
            {
                self.edits.push(Fix::safe_edit(Edit::range_replacement(
                    "export".to_owned(),
                    keyword,
                )));
            }
            return;
        }
        if import.names.is_empty() || !import.names.iter().all(is_redundant_alias) {
            return;
        }
        let Some(keyword) = from_import_keyword_range(self.source, import) else {
            return;
        };

        let mut edits = vec![Edit::range_replacement("export".to_owned(), keyword)];
        for alias in &import.names {
            edits.push(Edit::range_deletion(TextRange::new(
                alias.name.end(),
                alias.end(),
            )));
        }
        // one fix: the keyword swap and the `as` deletions are only correct
        // together, so a range conflict must drop the whole statement's rewrite
        let (first, rest) = edits.split_first().expect("keyword edit always present");
        self.edits
            .push(Fix::safe_edits(first.clone(), rest.to_vec()));
    }
}

impl<'ast> Visitor<'ast> for ExportImportReverse<'_> {
    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        if let Stmt::ImportFrom(import) = stmt
            && !import.is_export
        {
            self.rewrite(import);
        }
        walk_stmt(self, stmt);
    }
}

/// `name as name` — python's explicit re-export spelling. a star import has no
/// `as` clause at all, so it never matches
fn is_redundant_alias(alias: &Alias) -> bool {
    alias
        .asname
        .as_ref()
        .is_some_and(|asname| asname.id == alias.name.id)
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

    fn unchanged(input: &str) {
        check(input, input);
    }

    fn check_stub(input: &str, expected: &str) {
        let config = Config {
            is_stub: true,
            ..Config::test_default()
        };
        assert_eq!(reverse_transpile(input, &config).unwrap(), expected);
    }

    #[test]
    fn a_stub_star_import_is_a_star_export() {
        check_stub("from x import *\n", "from x export *\n");
        check_stub("from . import *\n", "from . export *\n");
    }

    #[test]
    fn a_star_import_of_a_module_with_no_all_is_a_star_export() {
        check("from x import *\n", "from x export *\n");
        check(
            "try:\n    from fast import *\nexcept ImportError:\n    from slow import *\n",
            "try:\n    from fast export *\nexcept ImportError:\n    from slow export *\n",
        );
    }

    #[test]
    fn a_module_with_an_all_of_its_own_keeps_its_star_imports() {
        unchanged(indoc! {r#"
            from x import *
            def api(): ...
            __all__ = ["api"]
        "#});
    }

    #[test]
    fn an_import_is_left_as_it_is() {
        unchanged("import json\nfrom typing import Any\nimport numpy as np\n");
    }

    #[test]
    fn single_name() {
        check("from x import y as y\n", "from x export y\n");
    }

    #[test]
    fn multiple_names() {
        check("from x import a as a, b as b\n", "from x export a, b\n");
    }

    #[test]
    fn dotted_module() {
        check("from a.b.c import d as d\n", "from a.b.c export d\n");
    }

    #[test]
    fn relative_module() {
        check("from .mod import y as y\n", "from .mod export y\n");
    }

    #[test]
    fn relative_no_module() {
        check("from . import y as y\n", "from . export y\n");
    }

    #[test]
    fn module_named_import() {
        check("from import_ import y as y\n", "from import_ export y\n");
    }

    #[test]
    fn parenthesized() {
        check(
            indoc! {"
                from x import (
                    a as a,
                    b as b,
                )
            "},
            indoc! {"
                from x export (
                    a,
                    b,
                )
            "},
        );
    }

    #[test]
    fn inline_comment_preserved() {
        check(
            "from x import y as y  # noqa\n",
            "from x export y  # noqa\n",
        );
    }

    #[test]
    fn inside_function_body() {
        check(
            indoc! {"
                def f():
                    from x import y as y
            "},
            indoc! {"
                def f():
                    from x export y
            "},
        );
    }

    #[test]
    fn mixed_aliases_unchanged() {
        // no single-keyword basedpython spelling covers a partial re-export
        unchanged("from x import a as a, b\n");
    }

    #[test]
    fn plain_import_unchanged() {
        unchanged("from x import y\n");
    }

    #[test]
    fn renaming_alias_unchanged() {
        unchanged("from x import a as b\n");
    }

    #[test]
    fn module_import_unchanged() {
        // `import x as x` already re-exports
        unchanged("import x as x\n");
    }

    /// a star import of the module the `.by` lowers to binds what the star imports of the
    /// python bound, as it ran
    #[test]
    fn a_star_import_round_trips() {
        let python = "from os.path import *\ndef f(): ...\n";
        let by = reverse_transpile(python, &Config::test_default()).unwrap();
        assert_eq!(by, "from os.path export *\ndef f(): ...\n");
        let config = Config {
            generate_dunder_all: true,
            ..Config::test_default()
        };
        let lowered = crate::transpile(&by, &config).unwrap();
        let body = &lowered[lowered.find("from os.path").unwrap()..];
        assert_eq!(
            body,
            indoc! {r#"
                from os.path import *; _by_star_export("__by_star_exports__", "os.path", 0)
                def f(): ...
                __all__ = ["f"]
                __all__ += _by_exported_names(__all__, (), "__by_star_exports__")
            "#},
        );
    }

    /// the two directions compose: reversing then transpiling is the identity
    #[test]
    fn round_trips() {
        let python = "from x import a as a, b as b\n";
        let by = reverse_transpile(python, &Config::test_default()).unwrap();
        assert_eq!(by, "from x export a, b\n");
        assert_eq!(
            crate::transpile(&by, &Config::test_default()).unwrap(),
            crate::python_passthrough::lazify_expected(python)
        );
    }
}
