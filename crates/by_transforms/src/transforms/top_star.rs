//! AST pass that lowers basedpython `X[..., *, ...]` to
//! `ty_extensions.Top[X[..., Any, ...]]`.
//!
//! The parser produces `ExprSubscript` slices with one or more
//! `Starred(Name(id="", ctx=Invalid))` markers. Each marker becomes
//! `Any` in the lowered slice, concrete elements pass through unchanged.
//! Markers nested inside type-position binops (e.g. `list[int | *]` →
//! `Top[list[int | Any]]`) are also rewritten — the walk stops at nested
//! `Subscript` boundaries so the marker binds to its enclosing subscript.
//!
//! traversal is delegated to [`type_expr_walker`], so the marker is
//! recognised in every type position consistently with other type-position
//! transforms
//!
//! [`type_expr_walker`]: crate::transforms::type_expr_walker

use ruff_python_ast::helpers::top_star_marker_ranges_in_slice;
use ruff_python_ast::{Expr, ModModule, Stmt};
use ruff_text_size::{Ranged, TextRange};

use super::ast_driver::{AstPass, Fragment, PassContext};
use super::repeated_underscore::WrittenNames;
use super::type_expr_walker::{Recurse, TypeExprVisitor, TypePos, walk_type_positions};

pub(crate) struct TopStar<'src> {
    written: WrittenNames<'src>,
}

impl<'src> TopStar<'src> {
    pub(crate) fn new(written: WrittenNames<'src>) -> Self {
        Self { written }
    }
}

impl AstPass for TopStar<'_> {
    fn run(&self, module: &mut ModModule, ctx: &mut PassContext) {
        let mut state = State {
            top: self.written.imported("ty_extensions", "Top"),
            any: self.written.imported("typing", "Any"),
            templates: Vec::new(),
            needs_top: false,
            needs_any: false,
        };
        let body: &[Stmt] = &module.body;
        walk_type_positions(body, None, &mut state);
        ctx.template_edits.extend(state.templates);
        if state.needs_top {
            ctx.required_imports
                .push(self.written.import_from("ty_extensions", &["Top"]));
        }
        if state.needs_any {
            ctx.required_imports
                .push(self.written.import_from("typing", &["Any"]));
        }
    }
}

struct State {
    /// the names `ty_extensions.Top` and `typing.Any` are written under
    top: String,
    any: String,
    templates: Vec<(TextRange, Vec<Fragment>)>,
    needs_top: bool,
    needs_any: bool,
}

impl TypeExprVisitor for State {
    fn visit(&mut self, expr: &Expr, _pos: TypePos) -> Recurse {
        if let Expr::Subscript(s) = expr {
            let mut markers = top_star_marker_ranges_in_slice(&s.slice);
            if markers.is_empty() {
                return Recurse::Descend;
            }
            self.needs_top = true;
            self.needs_any = true;
            markers.sort_by_key(|marker| marker.start());
            // the subscript passes through as written but for its markers, so what lowers
            // inside it, a name, a nested `X[*]`, is lowered there too
            let mut fragments = vec![Fragment::Lit(format!("{}[", self.top))];
            let mut cursor = s.start();
            for marker in markers {
                fragments.push(Fragment::Src(TextRange::new(cursor, marker.start())));
                fragments.push(Fragment::Lit(self.any.clone()));
                cursor = marker.end();
            }
            fragments.push(Fragment::Src(TextRange::new(cursor, s.end())));
            fragments.push(Fragment::Lit("]".to_string()));
            self.templates.push((expr.range(), fragments));
        }
        Recurse::Descend
    }
}

#[cfg(test)]
mod tests {
    use crate::config::PythonVersion;
    use crate::python_passthrough::unchanged;
    use crate::{Config, transpile};
    use indoc::indoc;

    fn check(input: &str, expected: &str) {
        assert_eq!(
            transpile(input, &Config::test_default()).unwrap(),
            crate::python_passthrough::lazify_expected(expected)
        );
    }

    #[test]
    fn simple_list() {
        check(
            "a: list[*]\n",
            indoc! {"
                from ty_extensions import Top
                from typing import Any
                a: Top[list[Any]]
            "},
        );
    }

    #[test]
    fn dict_star() {
        check(
            "a: dict[*, *]\n",
            indoc! {"
                from ty_extensions import Top
                from typing import Any
                a: Top[dict[Any, Any]]
            "},
        );
    }

    #[test]
    fn triple_star() {
        check(
            "a: X[*, *, *]\n",
            indoc! {"
                from ty_extensions import Top
                from typing import Any
                a: Top[X[Any, Any, Any]]
            "},
        );
    }

    #[test]
    fn in_union() {
        check(
            "a: list[*] | int\n",
            indoc! {"
                from ty_extensions import Top
                from typing import Any
                a: Top[list[Any]] | int
            "},
        );
    }

    #[test]
    fn in_function_signature() {
        check(
            "def f(x: list[*]) -> set[*]: ...\n",
            indoc! {"
                from ty_extensions import Top
                from typing import Any
                def f(x: Top[list[Any]]) -> Top[set[Any]]: ...
            "},
        );
    }

    #[test]
    fn nested_attribute_value() {
        check(
            "a: collections.abc.Mapping[*]\n",
            indoc! {"
                from ty_extensions import Top
                from typing import Any
                a: Top[collections.abc.Mapping[Any]]
            "},
        );
    }

    #[test]
    fn regular_subscript_unchanged() {
        unchanged("a: list[int]\n");
    }

    #[test]
    fn mixed_str_then_star() {
        check(
            "a: dict[str, *]\n",
            indoc! {"
                from ty_extensions import Top
                from typing import Any
                a: Top[dict[str, Any]]
            "},
        );
    }

    #[test]
    fn mixed_star_then_int() {
        check(
            "a: dict[*, int]\n",
            indoc! {"
                from ty_extensions import Top
                from typing import Any
                a: Top[dict[Any, int]]
            "},
        );
    }

    #[test]
    fn mixed_in_function() {
        check(
            "def f(data: dict[str, *]): ...\n",
            indoc! {"
                from ty_extensions import Top
                from typing import Any
                def f(data: Top[dict[str, Any]]): ...
            "},
        );
    }

    #[test]
    fn mixed_three_args_middle_star() {
        check(
            "a: X[int, *, str]\n",
            indoc! {"
                from ty_extensions import Top
                from typing import Any
                a: Top[X[int, Any, str]]
            "},
        );
    }

    #[test]
    fn star_in_union_right() {
        check(
            "a: list[int | *]\n",
            indoc! {"
                from ty_extensions import Top
                from typing import Any
                a: Top[list[int | Any]]
            "},
        );
    }

    #[test]
    fn star_in_union_left() {
        check(
            "a: list[* | int]\n",
            indoc! {"
                from ty_extensions import Top
                from typing import Any
                a: Top[list[Any | int]]
            "},
        );
    }

    #[test]
    fn star_in_union_middle() {
        check(
            "a: list[int | * | str]\n",
            indoc! {"
                from ty_extensions import Top
                from typing import Any
                a: Top[list[int | Any | str]]
            "},
        );
    }

    #[test]
    fn star_in_union_inside_dict_value() {
        check(
            "a: dict[str, int | *]\n",
            indoc! {"
                from ty_extensions import Top
                from typing import Any
                a: Top[dict[str, int | Any]]
            "},
        );
    }

    #[test]
    fn star_in_function_signature_union() {
        check(
            "def f(a: list[int | *]): ...\n",
            indoc! {"
                from ty_extensions import Top
                from typing import Any
                def f(a: Top[list[int | Any]]): ...
            "},
        );
    }

    #[test]
    fn star_in_class_base() {
        check(
            "class C(list[*]): ...\n",
            indoc! {"
                from ty_extensions import Top
                from typing import Any
                class C(Top[list[Any]]): ...
            "},
        );
    }

    #[test]
    fn nested_star() {
        check(
            "a: dict[*, list[*]]\n",
            indoc! {"
                from ty_extensions import Top
                from typing import Any
                a: Top[dict[Any, Top[list[Any]]]]
            "},
        );
    }

    /// below 3.12 a type parameter is written as a module-level `TypeVarTuple` of its own name,
    /// and the name is written so inside the subscript too
    #[test]
    fn type_parameter_inside() {
        let out = transpile(
            "def f[*Ts](a: tuple[*Ts, *]): ...\n",
            &Config {
                min_version: PythonVersion::PY311,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            out.contains("def f(a: Top[tuple[*_Ts, Any]]): ..."),
            "{out}"
        );
    }
}
