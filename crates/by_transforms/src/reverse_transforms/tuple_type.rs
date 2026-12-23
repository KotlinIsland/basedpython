//! reverse of `crate::transforms::annotation`:
//!   `tuple[int, str]`           → `(int, str)` in annotation positions
//!   `tuple[int]`                → `(int,)`
//!   `tuple[int, ...]`           → `(*: int)`
//!   `tuple[Any, ...]`           → `(*dynamic)`, whose length is gradual to the typing spec
//!   `A[*tuple[int, ...]]`       → `A[*=int]`
//!
//! only fires on the builtin `tuple` subscript in annotation positions.
//!
//! the rewrite is emitted as two edits over the brackets — `tuple[` becomes `(`
//! and `]` becomes `)` — rather than one replacement rendered over the whole
//! expression. the element text is then never re-rendered, so another
//! transform's edit inside it survives (a whole-expression replacement built
//! from raw source would silently undo it) and the source's line breaks are
//! kept

use ruff_diagnostics::{Edit, Fix};
use ruff_python_ast::visitor::Visitor;
use ruff_python_ast::{Expr, Stmt};
use ruff_text_size::{Ranged, TextRange, TextSize};

use super::callable::callable_parts;
use crate::type_info::{TypeInfo, trailing_name};

pub(crate) struct TupleTypeReverse<'src> {
    source: &'src str,
    types: &'src dyn TypeInfo,
    /// in a stub the list of a `Callable[[A, B], R]` is left as it is, see
    /// [`CallableReverse::stub`](super::callable::CallableReverse::stub)
    is_stub: bool,
    pub(crate) edits: Vec<Fix>,
}

impl<'src> TupleTypeReverse<'src> {
    pub(crate) fn new(source: &'src str, types: &'src dyn TypeInfo, is_stub: bool) -> Self {
        Self {
            source,
            types,
            is_stub,
            edits: Vec::new(),
        }
    }

    /// offset just past the `[` opening a subscript's slice
    fn open_bracket_end(&self, value_end: TextSize) -> TextSize {
        let from = usize::from(value_end);
        let offset = self.source[from..].find('[').map_or(0, |i| i + 1);
        value_end + TextSize::try_from(offset).unwrap_or_default()
    }

    /// whether a `,` already sits between `after` and the subscript's `]`
    fn has_trailing_comma(&self, after: TextSize, close: TextSize) -> bool {
        self.source[usize::from(after)..usize::from(close)]
            .trim_end()
            .ends_with(',')
    }

    fn replace(&mut self, range: TextRange, text: &str) {
        let edit = if text.is_empty() {
            Edit::range_deletion(range)
        } else {
            Edit::range_replacement(text.to_owned(), range)
        };
        self.edits.push(Fix::safe_edit(edit));
    }

    fn is_tuple_name(&self, expr: &Expr) -> bool {
        is_tuple_name(self.types, expr)
    }

    fn is_type_context_subscript(&self, value: &Expr) -> bool {
        trailing_name(value).is_some() && self.types.subscript_is_type_context(value)
    }

    /// rewrites `run`, any number of `element` as python writes it, to open with
    /// `any_number_of` instead, or with the `*` of `*dynamic` where the element is `Any`
    fn rewrite_run(&mut self, run: TextRange, element: &Expr, any_number_of: &str, close: &str) {
        let any_number_of = if self.types.is_any(element) {
            any_number_of
                .trim_end_matches([' ', ':', '=', '*'])
                .to_owned()
                + "*"
        } else {
            any_number_of.to_owned()
        };
        self.replace(TextRange::new(run.start(), element.start()), &any_number_of);
        self.replace(TextRange::new(element.end(), run.end()), close);
        self.visit_type_expr(element);
    }

    /// walk an element of a list of types: `any_number_of` is how a run of one type opens there
    fn visit_element(&mut self, element: &Expr, any_number_of: &str) {
        match unpacked_run(self.types, element) {
            Some(run) => self.rewrite_run(element.range(), run, any_number_of, ""),
            None => self.visit_type_expr(element),
        }
    }

    /// walk a type expression, emitting bracket edits for every `tuple[...]`
    /// within it
    fn visit_type_expr(&mut self, expr: &Expr) {
        match expr {
            Expr::Subscript(s) if self.is_tuple_name(&s.value) => {
                // homogeneous variadic `tuple[T, ...]` → `(*: T)`
                if let Some(element) = homogeneous_element(&s.slice) {
                    self.rewrite_run(s.range(), element, "(*: ", ")");
                    return;
                }
                let Some(elements) = tuple_elements(&s.slice) else {
                    return;
                };
                let (Some(first), Some(last)) = (elements.first(), elements.last()) else {
                    return;
                };
                // only the `tuple[` and the closing `]` are rewritten, so a
                // newline after the bracket and a trailing comma both survive —
                // a multi-line tuple type keeps its layout
                let open_end = self.open_bracket_end(s.value.end());
                let close_start = s.end() - TextSize::from(1);
                self.replace(TextRange::new(s.start(), open_end), "(");
                // `tuple[int]` → `(int,)` — a single positional needs the
                // trailing comma to disambiguate from a parenthesized
                // expression. an unpacked element (`tuple[*A]` → `(*A)`) is
                // already unambiguous, so it needs none
                let needs_comma = elements.len() == 1
                    && !first.is_starred_expr()
                    && unpacked_run(self.types, first).is_none()
                    && !self.has_trailing_comma(last.end(), close_start);
                self.replace(
                    TextRange::new(close_start, s.end()),
                    if needs_comma { ",)" } else { ")" },
                );
                for element in elements {
                    self.visit_element(element, "*: ");
                }
            }

            // the list of a `Callable[[A, B], R]` becomes the parameter list of an arrow
            Expr::Subscript(s)
                if !self.is_stub
                    && let Some((Expr::List(parameters), returns)) =
                        callable_parts(self.types, s) =>
            {
                for parameter in &parameters.elts {
                    self.visit_element(parameter, "*: ");
                }
                self.visit_type_expr(returns);
            }

            // propagate into the slice of any other type-context subscript
            Expr::Subscript(s) if self.is_type_context_subscript(&s.value) => {
                match s.slice.as_ref() {
                    Expr::Tuple(arguments) if !arguments.parenthesized => {
                        for argument in &arguments.elts {
                            self.visit_element(argument, "*=");
                        }
                    }
                    argument => self.visit_element(argument, "*="),
                }
            }

            Expr::BinOp(b) => {
                self.visit_type_expr(&b.left);
                self.visit_type_expr(&b.right);
            }

            // an unparenthesized tuple is a subscript slice; a parenthesized one
            // is a basedpython tuple type that may nest more
            Expr::Tuple(t) => {
                for element in &t.elts {
                    self.visit_type_expr(element);
                }
            }

            Expr::List(l) => {
                for element in &l.elts {
                    self.visit_type_expr(element);
                }
            }

            Expr::Starred(s) => self.visit_type_expr(&s.value),

            _ => {}
        }
    }
}

/// whether `expr` names python's tuple type, `tuple` or `typing.Tuple`, where it is subscripted
pub(super) fn is_tuple_name(types: &dyn TypeInfo, expr: &Expr) -> bool {
    matches!(trailing_name(expr), Some("tuple" | "Tuple")) && types.subscript_is_type_context(expr)
}

/// what an unpack unpacks, `T` in `*T` and in `Unpack[T]`
fn unpack_operand<'a>(types: &dyn TypeInfo, expr: &'a Expr) -> Option<&'a Expr> {
    match expr {
        Expr::Starred(starred) => Some(&starred.value),
        Expr::Subscript(subscript)
            if trailing_name(&subscript.value) == Some("Unpack")
                && types.subscript_is_type_context(&subscript.value) =>
        {
            Some(&subscript.slice)
        }
        _ => None,
    }
}

/// the element type of a run of any number of it, `T` in `*tuple[T, ...]` and in
/// `Unpack[tuple[T, ...]]`
pub(super) fn unpacked_run<'a>(types: &dyn TypeInfo, expr: &'a Expr) -> Option<&'a Expr> {
    let Expr::Subscript(subscript) = unpack_operand(types, expr)? else {
        return None;
    };
    is_tuple_name(types, &subscript.value)
        .then(|| homogeneous_element(&subscript.slice))
        .flatten()
}

/// the elements of a `tuple[...]` slice, or `None` when the slice has no
/// denotable basedpython form: `tuple[()]` (the empty tuple) and a
/// parenthesized slice, which the subscript reverse owns
fn tuple_elements(slice: &Expr) -> Option<Vec<&Expr>> {
    match slice {
        Expr::Tuple(t) if !t.parenthesized => Some(t.elts.iter().collect()),
        Expr::Tuple(_) => None,
        other => Some(vec![other]),
    }
}

/// the element type of a homogeneous `tuple[T, ...]` slice
pub(super) fn homogeneous_element(slice: &Expr) -> Option<&Expr> {
    let Expr::Tuple(t) = slice else {
        return None;
    };
    match t.elts.as_slice() {
        [element, Expr::EllipsisLiteral(_)] if !t.parenthesized => Some(element),
        _ => None,
    }
}

impl<'ast> Visitor<'ast> for TupleTypeReverse<'_> {
    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        crate::transforms::source_util::for_each_annotation_in_stmt(stmt, |ann| {
            self.visit_type_expr(ann);
        });
    }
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

    #[test]
    fn simple_tuple() {
        check("a: tuple[int, str]\n", "a: (int, str)\n");
    }

    #[test]
    fn variadic_tuple_round_trip() {
        // forward `(int, *: str)` lowers to `tuple[int, *tuple[str, ...]]`;
        // reverse must restore the basedpython spelling
        check("b: tuple[int, *tuple[str, ...]]\n", "b: (int, *: str)\n");
    }

    #[test]
    fn single_element() {
        check("a: tuple[int]\n", "a: (int,)\n");
    }

    /// an unpacked element keeps its star; the lone-element form needs no
    /// trailing comma, since the star already makes it a tuple
    #[test]
    fn unpacked_element() {
        check("a: tuple[*A]\n", "a: (*A)\n");
    }

    #[test]
    fn unpacked_element_after_a_prefix() {
        check("a: tuple[int, *A]\n", "a: (int, *A)\n");
    }

    #[test]
    fn nested_tuple() {
        check(
            "a: tuple[int, tuple[str, float]]\n",
            "a: (int, (str, float))\n",
        );
    }

    #[test]
    fn tuple_in_union() {
        check("a: tuple[int, str] | None\n", "a: (int, str)?\n");
    }

    #[test]
    fn tuple_in_subscript() {
        check("a: list[tuple[int, str]]\n", "a: list[(int, str)]\n");
    }

    #[test]
    fn function_annotation() {
        check(
            indoc! {"
                def f(x: tuple[int, str]) -> tuple[bool, float]:
                    pass
            "},
            indoc! {"
                def f(x: (int, str)) -> (bool, float):
                    pass
            "},
        );
    }

    #[test]
    fn homogeneous_tuple_to_variadic() {
        // tuple[int, ...] round-trips to the basedpython variadic spelling
        // `(*: int)` so `(*args: T)` ↔ `tuple[T, ...]` is symmetric
        check("a: tuple[int, ...]\n", "a: (*: int)\n");
    }

    /// the elements keep an edit another reverse transform made inside them —
    /// a whole-expression replacement rendered from raw source would undo it
    #[test]
    fn keeps_a_nested_rewrite() {
        check(
            "from typing import Callable
a: tuple[Callable[[int], str], int]
",
            "from typing import Callable
a: ((int) -> str, int)
",
        );
    }

    /// a multi-line tuple type keeps its line breaks and trailing comma: only
    /// the brackets are rewritten
    #[test]
    fn multiline_layout_is_kept() {
        check(
            "a: tuple[\n    int,\n    str,\n]\n",
            "a: (\n    int,\n    str,\n)\n",
        );
    }

    /// a pep 695 bound is a type expression. in a basedpython file `T: (int, str)`
    /// is a tuple upper bound — constraints take the `constraints` keyword — so
    /// the conversion means what `tuple[int, str]` meant
    #[test]
    fn type_param_bound() {
        check(
            "class A[T: tuple[int, str]]: ...\n",
            "class A[T: (int, str)]\n",
        );
    }

    #[test]
    fn type_param_default() {
        check(
            "class A[T = tuple[int, str]]: ...\n",
            "class A[T = (int, str)]\n",
        );
    }

    /// a class base is a runtime value position: `class C((str, int))` is an
    /// invalid base that raises `TypeError`, so the tuple type stays subscripted
    #[test]
    fn class_base_left_alone() {
        check(
            "class A(tuple[str, int]): ...\n",
            "class A(tuple[str, int])\n",
        );
    }

    /// an alias declared the legacy way is a type expression too
    #[test]
    fn type_alias_value() {
        check(
            "from typing import TypeAlias
Alias: TypeAlias = tuple[int, str]
",
            "from typing import TypeAlias
type Alias = (int, str)
",
        );
    }

    #[test]
    fn value_context_unchanged() {
        check("x = tuple[int, str]\n", "x = tuple[int, str]\n");
    }
}
