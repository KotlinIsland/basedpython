//! reverse of what python and basedpython read differently in a type that is no annotation: the
//! value of an old-style alias, a class base, the argument of a `cast` or of `TypeVar(bound=…)`
//!   `H = Callable[..., int]`  → `H = Callable[dynamic, int]`
//!   `W = tuple[int, ...]`     → `W = tuple[*=int]`
//!   `C = PS[...]`             → `C = PS[dynamic]`
//!   `R = dict[str, list]`     → `R = dict[str, list[dynamic]]`
//!
//! python evaluates such a type where it stands, so it keeps the form it is written in, and only
//! what basedpython gives another meaning is rewritten. an annotation is given basedpython's own
//! syntax by the other reverse transforms

use ruff_diagnostics::{Edit, Fix};
use ruff_python_ast::{Expr, ExprSubscript, Stmt};
use ruff_text_size::{Ranged, TextRange, TextSize};

use super::callable::callable_parts;
use super::dynamic_keyword::dynamic_arguments;
use super::tuple_type::{homogeneous_element, is_tuple_name};
use crate::transforms::source_util::for_each_annotation_in_stmt;
use crate::transforms::type_expr_walker::{
    Recurse, RootKind, TypeExprVisitor, TypePos, walk_type_positions,
};
use crate::type_info::{TypeInfo, trailing_name};

/// the edits that keep the meaning of every type written as a value in `stmts`
pub(crate) fn value_type_edits(source: &str, stmts: &[Stmt], types: &dyn TypeInfo) -> Vec<Fix> {
    let mut annotations = Vec::new();
    for stmt in stmts {
        for_each_annotation_in_stmt(stmt, |annotation| annotations.push(annotation.range()));
    }
    annotations.sort_by_key(Ranged::start);
    let mut reverse = ValueTypeReverse {
        source,
        types,
        annotations,
        is_annotation: false,
        edits: Vec::new(),
    };
    walk_type_positions(stmts, Some(types), &mut reverse);
    reverse.edits
}

struct ValueTypeReverse<'a> {
    source: &'a str,
    types: &'a dyn TypeInfo,
    /// the types the other reverse transforms rewrite, in source order
    annotations: Vec<TextRange>,
    is_annotation: bool,
    edits: Vec<Fix>,
}

impl ValueTypeReverse<'_> {
    fn replace(&mut self, range: TextRange, text: &str) {
        let edit = if text.is_empty() {
            Edit::range_deletion(range)
        } else {
            Edit::range_replacement(text.to_owned(), range)
        };
        self.edits.push(Fix::safe_edit(edit));
    }

    fn is_in_annotation(&self, range: TextRange) -> bool {
        let after = self
            .annotations
            .partition_point(|annotation| annotation.start() <= range.start());
        self.annotations[..after]
            .iter()
            .rev()
            .any(|annotation| annotation.contains_range(range))
    }

    /// rewrites the `int, ...` of `tuple[int, ...]`, whose first element is `element`
    fn rewrite_run(&mut self, tuple: &ExprSubscript, element: &Expr) {
        let after = usize::from(element.end());
        let slice_end = tuple.slice.end();
        let Some(comma) = self.source[after..usize::from(slice_end)].find(',') else {
            return;
        };
        let comma = element.end() + TextSize::try_from(comma).unwrap_or_default();
        if self.types.is_any(element) {
            self.replace(element.range(), "*dynamic");
        } else {
            let start = tuple.slice.start();
            self.edits
                .push(Fix::safe_edit(Edit::insertion("*=".to_owned(), start)));
        }
        self.replace(TextRange::new(comma, slice_end), "");
    }

    fn visit_subscript(&mut self, subscript: &ExprSubscript) {
        if let Some((parameters, _)) = callable_parts(self.types, subscript) {
            if parameters.is_ellipsis_literal_expr() {
                self.replace(parameters.range(), "dynamic");
            }
        } else if is_tuple_name(self.types, &subscript.value) {
            if let Some(element) = homogeneous_element(&subscript.slice) {
                self.rewrite_run(subscript, element);
            }
        } else if trailing_name(&subscript.value) == Some("Concatenate")
            && self.types.subscript_is_type_context(&subscript.value)
        {
            if let Expr::Tuple(arguments) = subscript.slice.as_ref()
                && let Some(tail @ Expr::EllipsisLiteral(_)) = arguments.elts.last()
            {
                self.replace(tail.range(), "dynamic");
            }
        } else {
            // no type argument but a parameter list is a `...`
            let arguments = match subscript.slice.as_ref() {
                Expr::Tuple(arguments) if !arguments.parenthesized => arguments.elts.as_slice(),
                argument => std::slice::from_ref(argument),
            };
            for argument in arguments {
                if argument.is_ellipsis_literal_expr() {
                    self.replace(argument.range(), "dynamic");
                }
            }
        }
    }
}

impl TypeExprVisitor for ValueTypeReverse<'_> {
    fn enter_root(&mut self, kind: RootKind) {
        self.is_annotation = kind == RootKind::Annotation;
    }

    fn visit(&mut self, expr: &Expr, _pos: TypePos) -> Recurse {
        if self.is_annotation || self.is_in_annotation(expr.range()) {
            return Recurse::Stop;
        }
        match expr {
            Expr::Subscript(subscript) => self.visit_subscript(subscript),
            Expr::Name(_) | Expr::Attribute(_) => {
                if let Some(arguments) = dynamic_arguments(self.types, expr) {
                    let at = expr.end();
                    self.edits.push(Fix::safe_edit(Edit::insertion(
                        format!("[{arguments}]"),
                        at,
                    )));
                }
            }
            _ => {}
        }
        Recurse::Descend
    }
}

#[cfg(test)]
mod tests {
    use crate::{Config, reverse_transpile, transpile};
    use indoc::indoc;

    fn check(input: &str, expected: &str) {
        let reversed = reverse_transpile(input, &Config::test_default()).unwrap();
        assert_eq!(reversed, expected);
    }

    /// what is reversed says the same thing once it is lowered again
    #[track_caller]
    fn check_round_trip(input: &str, reversed: &str, lowered: &str) {
        check(input, reversed);
        let again = transpile(reversed, &Config::test_default()).unwrap();
        assert!(again.contains(lowered), "{again}");
    }

    #[test]
    fn callables() {
        check_round_trip(
            "from collections.abc import Callable\nH = Callable[..., int]\n",
            "from collections.abc import Callable\nH = Callable[dynamic, int]\n",
            "H = Callable[..., int]",
        );
        check_round_trip(
            "from typing import Any, Callable, TypeVar\nF = TypeVar(\"F\", bound=Callable[..., Any])\n",
            "from typing import Any, Callable, TypeVar\nF = TypeVar(\"F\", bound=Callable[dynamic, Any])\n",
            "bound=Callable[..., Any]",
        );
    }

    #[test]
    fn tuples() {
        check_round_trip(
            "W = tuple[int, ...]\n",
            "W = tuple[*=int]\n",
            "W = tuple[Unpack[tuple[int, ...]]]",
        );
        check(
            "from typing import Any\nW = tuple[Any, ...]\n",
            "from typing import Any\nW = tuple[*dynamic]\n",
        );
        check("W = tuple[int, str]\n", "W = tuple[int, str]\n");
    }

    #[test]
    fn a_class_base() {
        check(
            "from collections.abc import Callable\nclass A(dict[str, Callable[..., int]]):\n    x = 1\n",
            "from collections.abc import Callable\nclass A(dict[str, Callable[dynamic, int]]):\n    x = 1\n",
        );
        check(
            "class A(dict[str, list]):\n    x = 1\n",
            "class A(dict[str, list[dynamic]]):\n    x = 1\n",
        );
        check("class A(list):\n    x = 1\n", "class A(list):\n    x = 1\n");
    }

    #[test]
    fn a_param_spec() {
        check(
            indoc! {"
                class A[**P]:
                    x = 1

                C = A[...]
            "},
            indoc! {"
                class A[P: (...)]:
                    x = 1

                C = A[dynamic]
            "},
        );
    }

    /// a value that is no type keeps its `...`
    #[test]
    fn a_value() {
        check(
            "def f(a): return a[..., 0], a[...]\n",
            "def f(a): return a[..., 0], a[...]\n",
        );
    }
}
