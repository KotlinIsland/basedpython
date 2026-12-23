//! reverse of `crate::transforms::callable`:
//!   `Callable[[int], int]`       → `(int) -> int`
//!   `Callable[[int, str], bool]` → `(int, str) -> bool`
//!   `Callable[[], None]`         → `() -> None`
//!   `Callable[..., int]`         → `Callable[dynamic, int]`
//!   `Callable[Concatenate[int, ...], int]` → `(int, *: *dynamic, **: **dynamic) -> int`
//!
//! only fires in annotation positions when `Callable` resolves to the typing import.
//!
//! a protocol with a `__call__`, which a callable type with named parameters or with a
//! type-parameter list of its own lowers to, is left as it is: it is a class, which other
//! code may name and test against, where a callable type is not
//!
//! the rewrite is emitted as edits over the punctuation — `Callable[[` becomes
//! `(`, the `],` between the parameters and the return becomes `) -> `, and the
//! closing `]` goes — rather than one replacement rendered over the whole
//! expression. the operand text is then never re-rendered, so another
//! transform's edit inside it survives (a whole-expression replacement built
//! from raw source would silently undo it) and the source's line breaks are kept

use ruff_diagnostics::{Edit, Fix};
use ruff_python_ast::visitor::Visitor;
use ruff_python_ast::{Expr, ExprSubscript, Stmt};
use ruff_text_size::{Ranged, TextRange, TextSize};

use crate::type_info::{TypeInfo, trailing_name};

pub(crate) struct CallableReverse<'src> {
    types: &'src dyn TypeInfo,
    /// in stub mode the `Callable[[A, B], R]` list form is left intact for
    /// `by_typeshed_patch`'s `arrow-callable`, which converts the same shapes
    /// but also parenthesises by precedence and handles `ParamSpec`,
    /// `Concatenate` and variadic parameter lists. the gradual
    /// `Callable[..., R]` form has no parameter list to get wrong and is always
    /// rewritten to `Callable[dynamic, R]`
    stub: bool,
    pub(crate) edits: Vec<Fix>,
}

impl<'src> CallableReverse<'src> {
    pub(crate) fn new(_source: &'src str, types: &'src dyn TypeInfo) -> Self {
        Self {
            types,
            stub: false,
            edits: Vec::new(),
        }
    }

    pub(crate) fn stub(mut self) -> Self {
        self.stub = true;
        self
    }

    fn replace(&mut self, range: TextRange, text: &str) {
        let edit = if text.is_empty() {
            Edit::range_deletion(range)
        } else {
            Edit::range_replacement(text.to_owned(), range)
        };
        self.edits.push(Fix::safe_edit(edit));
    }

    fn is_callable_name(&self, expr: &Expr) -> bool {
        is_callable_name(self.types, expr)
    }

    fn is_type_context_subscript(&self, value: &Expr) -> bool {
        trailing_name(value).is_some() && self.types.subscript_is_type_context(value)
    }

    /// the `...` that ends `subscript`, a `Concatenate[int, ...]`
    fn gradual_tail<'a>(&self, subscript: &'a ExprSubscript) -> Option<&'a Expr> {
        if trailing_name(&subscript.value) != Some("Concatenate")
            || !self.types.subscript_is_type_context(&subscript.value)
        {
            return None;
        }
        subscript
            .slice
            .as_tuple_expr()?
            .elts
            .last()
            .filter(|tail| tail.is_ellipsis_literal_expr())
    }

    /// rewrite the punctuation of `Callable[<params>, <ret>]` into the arrow
    /// form. `params_open` and `params_close` bound the text the parameters sit
    /// inside — the list brackets for `[A, B]`, the `...` itself for the gradual
    /// form — so the emitted parentheses land where they belong
    fn arrow_punctuation(
        &mut self,
        sub_range: TextRange,
        params_open: TextRange,
        params_close: TextRange,
        ret: &Expr,
    ) {
        self.replace(TextRange::new(sub_range.start(), params_open.end()), "(");
        self.replace(TextRange::new(params_close.start(), ret.start()), ") -> ");
        self.replace(TextRange::new(ret.end(), sub_range.end()), "");
    }

    /// walk a type expression, emitting arrow edits for every convertible
    /// `Callable[...]` within it
    fn visit_type_expr(&mut self, expr: &Expr) {
        match expr {
            Expr::Subscript(s) if self.is_callable_name(&s.value) => {
                let Some((params, ret)) = callable_parts(self.types, s) else {
                    return;
                };
                match params {
                    // `Callable[..., R]` takes any arguments, where `(...) -> R` is a callable
                    // whose parameters are unknown
                    Expr::EllipsisLiteral(ellipsis) => {
                        self.replace(ellipsis.range(), "dynamic");
                    }
                    Expr::Subscript(concatenate)
                        if let Some(tail) = self.gradual_tail(concatenate) =>
                    {
                        let open =
                            TextRange::new(concatenate.value.start(), concatenate.slice.start());
                        self.arrow_punctuation(
                            s.range(),
                            open,
                            TextRange::new(tail.end(), concatenate.end()),
                            ret,
                        );
                        self.replace(tail.range(), "*: *dynamic, **: **dynamic");
                        self.visit_type_expr(&concatenate.slice);
                    }
                    // the list form: in stub mode leave the `Callable[...]`
                    // wrapper intact but still descend, so a nested
                    // `Callable[..., R]` is converted
                    Expr::List(args) if !self.stub => {
                        let brackets = args.range();
                        let open =
                            TextRange::new(brackets.start(), brackets.start() + TextSize::from(1));
                        let close =
                            TextRange::new(brackets.end() - TextSize::from(1), brackets.end());
                        self.arrow_punctuation(s.range(), open, close, ret);
                        for arg in &args.elts {
                            self.visit_type_expr(arg);
                        }
                        self.visit_type_expr(ret);
                        return;
                    }
                    _ => {
                        self.visit_type_expr(params);
                        self.visit_type_expr(ret);
                        return;
                    }
                }
                self.visit_type_expr(ret);
            }

            // `Concatenate[int, ...]` is a parameter list that starts with an `int`
            Expr::Subscript(s) if let Some(tail) = self.gradual_tail(s) => {
                self.replace(TextRange::new(s.start(), s.slice.start()), "(");
                self.replace(tail.range(), "*: *dynamic, **: **dynamic");
                self.replace(TextRange::new(tail.end(), s.end()), ")");
                self.visit_type_expr(&s.slice);
            }

            Expr::Subscript(s) if self.is_type_context_subscript(&s.value) => {
                // a `...` given to a parameter pack leaves the parameters unchecked, where one
                // in a tuple type is a part of its spelling
                if !matches!(
                    trailing_name(&s.value),
                    Some("tuple" | "Tuple" | "Concatenate")
                ) {
                    let arguments = match s.slice.as_ref() {
                        Expr::Tuple(arguments) if !arguments.parenthesized => &arguments.elts,
                        argument => std::slice::from_ref(argument),
                    };
                    for argument in arguments {
                        if argument.is_ellipsis_literal_expr() {
                            self.replace(argument.range(), "dynamic");
                        }
                    }
                }
                self.visit_type_expr(&s.slice);
            }

            Expr::BinOp(b) => {
                self.visit_type_expr(&b.left);
                self.visit_type_expr(&b.right);
            }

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

impl<'ast> Visitor<'ast> for CallableReverse<'_> {
    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        crate::transforms::source_util::for_each_annotation_in_stmt(stmt, |ann| {
            self.visit_type_expr(ann);
        });
    }
}

/// the `(parameters, return)` of `subscript`, a `Callable[P, R]`
pub(super) fn callable_parts<'a>(
    types: &dyn TypeInfo,
    subscript: &'a ExprSubscript,
) -> Option<(&'a Expr, &'a Expr)> {
    if !is_callable_name(types, &subscript.value) {
        return None;
    }
    let Expr::Tuple(t) = subscript.slice.as_ref() else {
        return None;
    };
    match t.elts.as_slice() {
        [params, ret] if !t.parenthesized => Some((params, ret)),
        _ => None,
    }
}

/// whether `expr` names `Callable`, where it is subscripted
fn is_callable_name(types: &dyn TypeInfo, expr: &Expr) -> bool {
    trailing_name(expr) == Some("Callable") && types.subscript_is_type_context(expr)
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

    fn check_stub(input: &str, expected: &str) {
        let config = Config {
            is_stub: true,
            ..Config::test_default()
        };
        assert_eq!(reverse_transpile(input, &config).unwrap(), expected);
    }

    #[test]
    fn stub_keeps_list_form_but_rewrites_ellipsis() {
        // in stub mode the `Callable[[A], R]` list form is preserved (can't
        // carry `Unpack[Ts]`/`*Ts` through the arrow), but the gradual
        // `Callable[..., R]` form is still rewritten to `Callable[dynamic, R]`
        check_stub(
            "from typing import Callable\na: Callable[..., int]\nb: Callable[[int], str]\n",
            "from typing import Callable\na: Callable[dynamic, int]\nb: Callable[[int], str]\n",
        );
    }

    #[test]
    fn stub_rewrites_nested_ellipsis_inside_list_form() {
        check_stub(
            "from typing import Callable\na: Callable[[Callable[..., int]], str]\n",
            "from typing import Callable\na: Callable[[Callable[dynamic, int]], str]\n",
        );
    }

    #[test]
    fn simple_callable() {
        check(
            "from typing import Callable\na: Callable[[int], int]\n",
            "from typing import Callable\na: (int) -> int\n",
        );
    }

    #[test]
    fn no_args() {
        check(
            "from typing import Callable\na: Callable[[], None]\n",
            "from typing import Callable\na: () -> None\n",
        );
    }

    #[test]
    fn multi_args() {
        check(
            "from typing import Callable\na: Callable[[int, str], bool]\n",
            "from typing import Callable\na: (int, str) -> bool\n",
        );
    }

    #[test]
    fn ellipsis_args() {
        check(
            "from typing import Callable\na: Callable[..., int]\n",
            "from typing import Callable\na: Callable[dynamic, int]\n",
        );
    }

    #[test]
    fn ellipsis_args_nested_return() {
        check(
            "from typing import Callable\na: Callable[..., Callable[[int], str]]\n",
            "from typing import Callable\na: Callable[dynamic, (int) -> str]\n",
        );
    }

    #[test]
    fn callable_in_union() {
        check(
            "from typing import Callable\na: Callable[[int], int] | None\n",
            "from typing import Callable\na: (int) -> int?\n",
        );
    }

    #[test]
    fn nested_callable() {
        check(
            "from typing import Callable\na: Callable[[int], Callable[[str], bool]]\n",
            "from typing import Callable\na: (int) -> (str) -> bool\n",
        );
    }

    #[test]
    fn callable_in_function_signature() {
        check(
            indoc! {"
                from typing import Callable
                def f(x: Callable[[int], bool]) -> Callable[[str], None]:
                    pass
            "},
            indoc! {"
                from typing import Callable
                def f(x: (int) -> bool) -> (str) -> None:
                    pass
            "},
        );
    }

    #[test]
    fn callable_inside_list_subscript() {
        check(
            "from typing import Callable\na: list[Callable[[int], int]]\n",
            "from typing import Callable\na: list[(int) -> int]\n",
        );
    }

    /// the operands keep an edit another reverse transform made inside them —
    /// a whole-expression replacement rendered from raw source would undo it
    #[test]
    fn keeps_a_nested_rewrite() {
        check(
            "from typing import Callable
a: Callable[[tuple[int, str]], tuple[bool]]
",
            "from typing import Callable
a: ((int, str)) -> (bool,)
",
        );
    }

    /// an alias declared the legacy way is a type expression too
    #[test]
    fn type_alias_value() {
        check(
            "from typing import Callable, TypeAlias
Alias: TypeAlias = Callable[[int], str]
",
            "from typing import Callable, TypeAlias
type Alias = (int) -> str
",
        );
    }

    #[test]
    fn shadowed_callable_unchanged() {
        check(
            indoc! {"
                Callable = object()
                a: Callable[[int], int]
            "},
            indoc! {"
                Callable = object()
                a: Callable[[int], int]
            "},
        );
    }
}
