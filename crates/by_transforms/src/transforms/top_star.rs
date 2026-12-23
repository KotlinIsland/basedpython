//! type-aware pass that lowers basedpython `X[..., *, ...]` to
//! `ty_extensions.Top[X[..., Any, ...]]`.
//!
//! The parser produces `ExprSubscript` slices with one or more
//! `Starred(Name(id="", ctx=Invalid))` markers. Each marker becomes
//! `Any` in the lowered slice, concrete elements pass through unchanged.
//! Markers nested inside type-position operators (e.g. `list[int | *]` →
//! `Top[list[int | Any]]`) are also rewritten — the walk stops at nested
//! `Subscript` boundaries so the marker binds to its enclosing subscript.
//!
//! the subscript is wrapped and each marker is replaced by an edit of its own, so a lowering of
//! an operator the marker is written in (`int & *`) writes the marker itself, as the shared
//! type-expression lowerer does through [`marker_rewrites`]
//!
//! a generic written without the arguments it needs, the `list` of `x: list`, is the same type
//! as `list[*]`, and stays as written: it is python's own spelling, which what reads annotations
//! at runtime understands
//!
//! traversal is delegated to [`type_expr_walker`], so the marker is
//! recognised in every type position consistently with other type-position
//! transforms
//!
//! [`type_expr_walker`]: crate::transforms::type_expr_walker

use std::collections::HashSet;

use ruff_python_ast::helpers::{is_top_star_marker, top_star_marker_ranges_in_slice};
use ruff_python_ast::visitor::{Visitor, walk_expr};
use ruff_python_ast::{Expr, Stmt};
use ruff_text_size::{Ranged, TextRange};

use super::ast_driver::{Fragment, Lowering, PassContext, TypeAwarePass};
use super::callable::unsaid_parameter_lists;
use super::repeated_underscore::WrittenNames;
use super::type_expr_walker::{Recurse, TypeExprVisitor, TypePos, walk_type_positions};
use crate::type_info::TypeInfo;

pub(crate) struct TopStar<'src> {
    written: WrittenNames<'src>,
}

impl<'src> TopStar<'src> {
    pub(crate) fn new(written: WrittenNames<'src>) -> Self {
        Self { written }
    }
}

impl TypeAwarePass for TopStar<'_> {
    fn lowering(&self) -> Option<Lowering> {
        Some(Lowering::TopStar)
    }

    fn run(&self, stmts: &[Stmt], types: &dyn TypeInfo, ctx: &mut PassContext) {
        let mut state = State {
            top: self.written.imported("ty_extensions", "Top"),
            any: self.written.imported("typing", "Any"),
            types,
            reads_any: false,
            templates: Vec::new(),
            markers: Vec::new(),
            lowered: HashSet::new(),
        };
        walk_type_positions(stmts, Some(types), &mut state);
        if !state.templates.is_empty() {
            ctx.required_imports
                .push(self.written.import_from("ty_extensions", &["Top"]));
        }
        if state.reads_any {
            ctx.required_imports
                .push(self.written.import_from("typing", &["Any"]));
        }
        ctx.template_edits.extend(state.templates);
        ctx.text_edits.extend(state.markers);
    }
}

struct State<'a> {
    types: &'a dyn TypeInfo,
    /// whether a marker is written as `Any`
    reads_any: bool,
    /// the names `ty_extensions.Top` and `typing.Any` are written under
    top: String,
    any: String,
    templates: Vec<(TextRange, Vec<Fragment>)>,
    markers: Vec<(TextRange, String)>,
    /// what is lowered already: the parser can make several nodes of one annotation, the
    /// accessors of a property among them, and what is written once is lowered once
    lowered: HashSet<TextRange>,
}

impl TypeExprVisitor for State<'_> {
    fn visit(&mut self, expr: &Expr, _pos: TypePos) -> Recurse {
        if let Expr::Subscript(subscript) = expr {
            let unsaid = unsaid_parameter_lists(subscript, self.types);
            for marker in top_star_marker_ranges_in_slice(&subscript.slice) {
                if self.lowered.insert(marker) {
                    // given to a `ParamSpec`, it is any parameter list
                    let is_list = unsaid.iter().any(|unsaid| unsaid.range() == marker);
                    self.reads_any |= !is_list;
                    let written = if is_list { "..." } else { &self.any };
                    self.markers.push((marker, written.to_owned()));
                }
            }
        }
        if top_star_markers(expr).is_some() && self.lowered.insert(expr.range()) {
            // the subscript passes through, so what lowers inside it, a name, an operator, a
            // nested `X[*]`, is lowered there too
            self.templates.push((
                expr.range(),
                vec![
                    Fragment::Lit(format!("{}[", self.top)),
                    Fragment::Src(expr.range()),
                    Fragment::Lit("]".to_owned()),
                ],
            ));
        }
        Recurse::Descend
    }
}

/// the markers of `expr`, where it is a generic's subscript holding any: `X[*]`, which reads
/// as `Top[X[Any]]`. a decorated type `@meta *` is a subscript the parser writes, which the
/// checker reads as the decorated type, its marker the `Any` it stands for
pub(crate) fn top_star_markers(expr: &Expr) -> Option<Vec<TextRange>> {
    let Expr::Subscript(subscript) = expr else {
        return None;
    };
    if subscript.is_type_decoration {
        return None;
    }
    let markers = top_star_marker_ranges_in_slice(&subscript.slice);
    (!markers.is_empty()).then_some(markers)
}

/// each marker written in `expr` as the `Any` it reads as, and the import that reads
pub(crate) fn marker_rewrites(
    written: WrittenNames,
    expr: &Expr,
) -> (Vec<(TextRange, String)>, Option<String>) {
    struct Markers(Vec<TextRange>);
    impl Visitor<'_> for Markers {
        fn visit_expr(&mut self, expr: &Expr) {
            if is_top_star_marker(expr) {
                self.0.push(expr.range());
            } else {
                walk_expr(self, expr);
            }
        }
    }
    let mut markers = Markers(Vec::new());
    markers.visit_expr(expr);
    if markers.0.is_empty() {
        return (Vec::new(), None);
    }
    let any = written.imported("typing", "Any");
    (
        markers
            .0
            .into_iter()
            .map(|marker| (marker, any.clone()))
            .collect(),
        Some(written.import_from("typing", &["Any"])),
    )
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
    fn in_a_parameter_list() {
        let out = transpile(
            indoc! {"
                class A[P: (*: *, **: *)]: ...
                class C[P: (*: *, **: *), R]: ...

                def f(a: A[(list[*], int)], b: C[(A[*],), str]): ...
            "},
            &Config {
                min_version: PythonVersion::PY313,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            out.contains("def f(a: A[[Top[list[Any]], int]], b: C[[Top[A[...]]], str]): ..."),
            "{out}"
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

    /// `list` is the same type as `list[*]`, and python's own spelling
    #[test]
    fn a_bare_generic_is_unchanged() {
        unchanged("def f(a: list, b: dict | None) -> tuple: ...\n");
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

    /// below 3.11 the unpack beside the marker is `Unpack[…]`, and the marker unpacks nothing
    #[test]
    fn type_parameter_inside_below_311() {
        let out = transpile(
            "def f[*Ts](a: tuple[*Ts, *]): ...\n",
            &Config {
                min_version: PythonVersion::PY310,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            out.contains("def f(a: Top[tuple[Unpack[_Ts], Any]]): ..."),
            "{out}"
        );
    }

    /// an unpacked top star unpacks the `Top[…]` the runtime builds
    #[test]
    fn unpacked_variadic() {
        let out = transpile(
            "def f(*args: *tuple[int, *]): ...\n",
            &Config {
                min_version: PythonVersion::PY311,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            out.contains("def f(*args: *Top[tuple[int, Any]]): ..."),
            "{out}"
        );
    }

    #[test]
    fn star_in_intersection() {
        check(
            "a: dict[int & *, str]\n",
            indoc! {"
                from ty_extensions import Intersection, Top
                from typing import Any
                a: Top[dict[Intersection[int, Any], str]]
            "},
        );
    }

    /// the negation folds to the `Any` ty reads it as
    #[test]
    fn star_in_negation() {
        check(
            "a: dict[-*, str]\n",
            indoc! {"
                from ty_extensions import Top
                from typing import Any
                a: Top[dict[Any, str]]
            "},
        );
    }

    #[test]
    fn intersection_arm() {
        check(
            "a: dict[str, int] & list[*]\n",
            indoc! {"
                from ty_extensions import Intersection, Top
                from typing import Any
                a: Intersection[dict[str, int], Top[list[Any]]]
            "},
        );
    }

    #[test]
    fn callable_parameter() {
        check(
            "def f(a: (list[*]) -> int): ...\n",
            indoc! {"
                from ty_extensions import Top
                from typing import Any, Callable
                def f(a: Callable[[Top[list[Any]]], int]): ...
            "},
        );
    }

    #[test]
    fn tuple_element() {
        check(
            "a: (list[*], int)\n",
            indoc! {"
                from ty_extensions import Top
                from typing import Any
                a: tuple[Top[list[Any]], int]
            "},
        );
    }

    #[test]
    fn polyfilled_bound() {
        check(
            "def f[T: (list[*], int)](): ...\n",
            indoc! {"
                from ty_extensions import Top
                from typing import Any, TypeVar
                _T = TypeVar(\"_T\", bound=tuple[Top[list[Any]], int])
                def f(): ...
            "},
        );
    }

    /// a class a type is hoisted to writes the field's type as a string, which python reads
    /// lazily and has to parse
    #[test]
    fn decorated_marker() {
        check(
            "meta = 1\ndef f(a: list[@meta *]): ...\n",
            indoc! {"
                from typing import Annotated, Any
                meta = 1
                def f(a: list[Annotated[Any, meta]]): ...
            "},
        );
    }

    #[test]
    fn init_field() {
        check(
            "class P:\n    init(self, let x: list[*])\n",
            indoc! {"
                from ty_extensions import Top
                from typing import Any
                class P:
                    def __init__(self, x: Top[list[Any]]):
                        self.x: Top[list[Any]] = x
            "},
        );
    }

    #[test]
    fn property_accessors() {
        let source = indoc! {"
            class P:
                var items: list[*] = []
                    get() = field
                    set(value):
                        field = value
        "};
        let out = transpile(source, &Config::test_default()).unwrap();
        assert!(!out.contains("Top[Top["), "{out}");
        assert_eq!(out.matches("Top[list[Any]]").count(), 3, "{out}");
    }

    #[test]
    fn hoisted_class_fields() {
        for source in [
            "def f(a: {\"x\": list[*]}): ...\n",
            "def f(a: protocol(x: list[*])): ...\n",
            "def f(a: (x: list[*], y: int)): ...\n",
            "a: (x: list[*], y: int) -> int\n",
        ] {
            let out = transpile(source, &Config::test_default()).unwrap();
            assert!(out.contains("Top[list[Any]]"), "{source}\n{out}");
            assert!(!out.contains("[*]"), "{source}\n{out}");
            assert!(!out.contains("Top[Top["), "{source}\n{out}");
        }
    }
}
