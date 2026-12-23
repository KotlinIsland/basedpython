use ruff_diagnostics::{Edit, Fix};
use ruff_python_ast::{
    AtomicNodeIndex, Expr, ExprCallableType, ExprSubscript, ExprTuple, Stmt, UnaryOp,
};
use ruff_python_trivia::{SimpleTokenKind, SimpleTokenizer};
use ruff_text_size::{Ranged, TextRange, TextSize};

use crate::Config;
use crate::transforms::ast_driver::{Fragment, PassContext, TypeAwarePass};
use crate::transforms::callable::{
    CallableSyntax, ParameterListElements, unsaid_parameter_lists, written_parameter_lists,
};
use crate::transforms::quotes::WrittenQuotes;
use crate::transforms::repeated_underscore::WrittenNames;
use crate::transforms::type_expr_walker::{
    Recurse, RootKind, TypeExprVisitor, TypePos, callable_parameter_type, keyword_field_value,
    subscript_arguments, walk_type_positions,
};
use crate::type_info::TypeInfo;

/// Rewrites tuple literal types in type positions.
///
/// `a: (int, str)` → `a: tuple[int, str]`
///
/// Fires in syntactic annotation positions (AnnAssign.annotation, parameter
/// annotations, FunctionDef.returns) and in type applications (subscripts
/// whose base is a known type, e.g. `list[(int, str)]`). Pure runtime
/// subscripts on unresolved names are left alone.
pub(crate) struct TupleLiteralType<'src> {
    written: WrittenNames<'src>,
    types: &'src dyn TypeInfo,
    /// the shared type-expression lowerer, which writes every tuple type this
    /// transform replaces, and everything inside it
    lowerer: CallableSyntax<'src>,
    edits: Vec<Fix>,
    templates: Vec<(TextRange, Vec<Fragment>)>,
    /// set when a parameter list was written with an `Any`
    needs_any_import: bool,
    /// set when a parameter list was written with a `Concatenate`
    needs_concatenate_import: bool,
    source: &'src str,
}

impl<'src> TupleLiteralType<'src> {
    fn new(
        source: &'src str,
        written: WrittenNames<'src>,
        quotes: &'src WrittenQuotes,
        types: &'src dyn TypeInfo,
        config: &Config,
        type_substitutions: &[(TextRange, String)],
    ) -> Self {
        let mut lowerer = CallableSyntax::new(source, written, quotes, config).with_types(types);
        for (range, rendered) in type_substitutions {
            lowerer.add_substitution(*range, rendered.clone());
        }
        Self {
            written,
            types,
            lowerer,
            edits: Vec::new(),
            templates: Vec::new(),
            needs_any_import: false,
            needs_concatenate_import: false,
            source,
        }
    }

    /// a parameter list given to a `ParamSpec`, `(int, name: str)`, as the list python gives it,
    /// `[int, Any]`, each type it writes passed through where it stands
    fn parameter_spec_list(&mut self, parameters: &ExprTuple) -> Vec<Fragment> {
        if let Some(last) = parameters.elts.last()
            && !parameters.has_parameter_shape()
        {
            return self.bracketed_types(parameters, last);
        }
        let elements = ParameterListElements::of(parameters, self.types);
        self.needs_any_import |= elements.types.contains(&None);
        self.needs_concatenate_import |= elements.is_open;
        let (open, close) = elements.enclosure(self.written);
        enclosed(
            open,
            elements.types.iter().map(|ty| match ty {
                Some(ty) => Fragment::Src(ty.range()),
                None => Fragment::Lit(self.written.imported("typing", "Any")),
            }),
            close,
        )
    }

    /// `(int, str)` as `[int, str]`, with the comments and line breaks it is written with. the
    /// comma after `last` goes, which only a tuple of one needs
    fn bracketed_types(&self, parameters: &ExprTuple, last: &Expr) -> Vec<Fragment> {
        let inner = TextRange::new(
            parameters.start() + TextSize::from(1),
            parameters.end() - TextSize::from(1),
        );
        let after_last = TextRange::new(last.end(), inner.end());
        let trailing_comma = SimpleTokenizer::new(self.source, after_last)
            .find(|token| token.kind() == SimpleTokenKind::Comma);
        let mut fragments = vec![Fragment::Lit("[".to_owned())];
        if let Some(comma) = trailing_comma {
            fragments.push(Fragment::Src(TextRange::new(inner.start(), comma.start())));
            fragments.push(Fragment::Src(TextRange::new(comma.end(), inner.end())));
        } else {
            fragments.push(Fragment::Src(inner));
        }
        fragments.push(Fragment::Lit("]".to_owned()));
        fragments
    }

    /// whether `expr` is a tuple type, or holds one the walk does not visit on its own: an arm
    /// of a union, an argument of a generic that is one
    fn holds_tuple_type(&self, expr: &Expr) -> bool {
        if self.lowerer.substitution_for(expr.range()).is_some() {
            return false;
        }
        match expr {
            Expr::Tuple(tuple) => is_tuple_type(tuple),
            Expr::BinOp(binary) => {
                self.holds_tuple_type(&binary.left) || self.holds_tuple_type(&binary.right)
            }
            Expr::Subscript(subscript) => subscript_arguments(&subscript.slice)
                .iter()
                .any(|argument| self.holds_tuple_type(keyword_field_value(argument))),
            _ => false,
        }
    }
}

impl TypeExprVisitor for TupleLiteralType<'_> {
    fn visit(&mut self, expr: &Expr, _pos: TypePos) -> Recurse {
        // the `?` of an optional is written where it stands, around whatever its operand becomes
        if matches!(expr, Expr::UnaryOp(u) if u.op == UnaryOp::Optional) {
            return Recurse::Descend;
        }
        // an unpacked annotation, `*args: *(int, str)`, keeps its star: `unpack` lowers that
        // to python's spelling on its own. rewriting the whole expression here would write over
        // that edit, so the type inside the star is rewritten on its own range
        if matches!(expr, Expr::Starred(_)) {
            return Recurse::Descend;
        }
        // basedpython: `Callable[(int, name: str), R]` writes the parameter list as a tuple. it
        // becomes python's list, with each parameter's type passed through where it stands, so
        // whatever lowers a parameter — a tuple type of its own, a forward reference quoted —
        // composes inside the list
        if let Expr::Subscript(s) = expr
            && let Some((parameters, _)) = callable_tuple_parameters(self.types, s)
        {
            self.templates
                .push((parameters.range(), callable_parameter_list(parameters)));
            return Recurse::Descend;
        }
        // a generic's type arguments are lowered one by one, each where it stands, so a
        // pass that writes one of them whole, a forward reference quoted where python reads
        // it lazily, wraps that argument's lowering rather than landing inside a rewrite of
        // the whole subscript
        if let Expr::Subscript(s) = expr {
            // a tuple given to a `ParamSpec` is a parameter list, `C[(int, str), R]`, rather than
            // a tuple type
            let written = written_parameter_lists(s, self.types);
            let unsaid = unsaid_parameter_lists(s, self.types);
            if !written.is_empty() || !unsaid.is_empty() {
                for parameters in written {
                    let list = self.parameter_spec_list(parameters);
                    self.templates.push((parameters.range(), list));
                }
                for parameters in unsaid.iter().filter(|unsaid| unsaid.is_tuple_expr()) {
                    self.edits.push(Fix::safe_edit(Edit::range_replacement(
                        "...".to_owned(),
                        parameters.range(),
                    )));
                }
                return Recurse::Descend;
            }
            if !matches!(s.slice.as_ref(), Expr::Tuple(t) if t.parenthesized && t.elts.is_empty()) {
                return Recurse::Descend;
            }
            if self.types.empty_slice_is_the_empty_tuple(&s.value) {
                self.edits.push(Fix::safe_edit(Edit::range_replacement(
                    format!("{}[()]", self.written.builtin("tuple")),
                    s.slice.range(),
                )));
            }
            return Recurse::Stop;
        }
        if self.holds_tuple_type(expr) {
            let lowered = self.lowerer.lower_type_expr(expr);
            self.edits.push(Fix::safe_edit(Edit::range_replacement(
                lowered,
                expr.range(),
            )));
        }
        Recurse::Stop
    }

    fn enter_root(&mut self, kind: RootKind) {
        self.lowerer.set_root(kind);
    }
}

pub(crate) struct TupleLiteralTypePass<'src> {
    source: &'src str,
    written: WrittenNames<'src>,
    quotes: &'src WrittenQuotes,
    config: Config,
}

impl<'src> TupleLiteralTypePass<'src> {
    pub(crate) fn new(
        source: &'src str,
        written: WrittenNames<'src>,
        quotes: &'src WrittenQuotes,
        config: Config,
    ) -> Self {
        Self {
            source,
            written,
            quotes,
            config,
        }
    }
}

impl TypeAwarePass for TupleLiteralTypePass<'_> {
    fn lowering(&self) -> Option<super::ast_driver::Lowering> {
        Some(super::ast_driver::Lowering::TupleLiteralType)
    }

    /// a tuple type it replaces is printed by the shared type-expression lowerer
    fn subsumes(&self) -> &'static [super::ast_driver::Lowering] {
        super::callable::TYPE_EXPRESSION
    }

    fn run(&self, stmts: &[Stmt], types: &dyn TypeInfo, ctx: &mut PassContext) {
        let type_substitutions = ctx.type_substitutions.clone();
        let mut inner = TupleLiteralType::new(
            self.source,
            self.written,
            self.quotes,
            types,
            &self.config,
            &type_substitutions,
        );
        walk_type_positions(stmts, Some(types), &mut inner);
        for (needed, name) in [
            (inner.needs_any_import, "Any"),
            (inner.needs_concatenate_import, "Concatenate"),
        ] {
            if needed {
                ctx.required_imports
                    .push(self.written.import_from("typing", &[name]));
            }
        }
        ctx.template_edits.append(&mut inner.templates);
        for fix in inner.edits {
            for edit in fix.edits() {
                let range = edit.range();
                let repl = edit.content().unwrap_or_default().to_owned();
                ctx.text_edits.push((range, repl));
            }
        }
        // whatever the lowerer spelled needs its own imports, and a
        // callable arrow among the elements needs its hoisted `Protocol` class.
        // our replacement covers the whole tuple, so the `callable` pass's own
        // visit never reaches these and cannot ask for them
        let defs = inner.lowerer.class_defs().to_owned();
        if !defs.is_empty() {
            ctx.required_imports
                .push(format!("{}\n", defs.trim_end_matches('\n')));
        }
        let (imports, helpers) = inner.lowerer.take_requirements();
        ctx.required_imports.extend(imports);
        ctx.runtime.extend(helpers);
    }
}

/// whether `tuple` is a tuple type, `(int, str)`, rather than an anonymous named tuple or the
/// arguments of a subscript
pub(crate) fn is_tuple_type(tuple: &ExprTuple) -> bool {
    tuple.parenthesized && !tuple.is_anon_named_tuple
}

/// `(int, name: str)`, a `Callable` parameter list written as a tuple, as python's list
/// `[int, str]`, each parameter's type passed through where it stands
fn callable_parameter_list(parameters: &ExprTuple) -> Vec<Fragment> {
    enclosed(
        "[".to_owned(),
        parameters
            .elts
            .iter()
            .filter_map(callable_parameter_type)
            .map(|ty| Fragment::Src(ty.range())),
        "]",
    )
}

/// `elements` with commas between them, after `open` and before `close`
fn enclosed(
    open: String,
    elements: impl IntoIterator<Item = Fragment>,
    close: &str,
) -> Vec<Fragment> {
    let mut fragments = vec![Fragment::Lit(open)];
    for (index, element) in elements.into_iter().enumerate() {
        if index > 0 {
            fragments.push(Fragment::Lit(", ".to_owned()));
        }
        fragments.push(element);
    }
    fragments.push(Fragment::Lit(close.to_owned()));
    fragments
}

/// the parameters and return of `Callable[(int, str), R]`, where basedpython writes the
/// parameter list as a tuple that python's list has a place for each parameter of. one with a
/// variadic is a [`callable_form_arrow`]
pub(crate) fn callable_tuple_parameters<'a>(
    types: &dyn TypeInfo,
    subscript: &'a ExprSubscript,
) -> Option<(&'a ExprTuple, &'a Expr)> {
    callable_form_tuple(types, subscript).filter(|(parameters, _)| {
        parameters
            .elts
            .iter()
            .all(|parameter| callable_parameter_type(parameter).is_some())
    })
}

/// `Callable[(int, *: str), R]` as the `(int, *: str) -> R` it is the same type as, where
/// python's list has no place for one of its parameters
pub(crate) fn callable_form_arrow(
    types: &dyn TypeInfo,
    subscript: &ExprSubscript,
) -> Option<ExprCallableType> {
    let (parameters, returns) = callable_form_tuple(types, subscript)?;
    parameters
        .elts
        .iter()
        .any(|parameter| callable_parameter_type(parameter).is_none())
        .then(|| ExprCallableType {
            receiver: None,
            args: parameters.elts.clone(),
            returns: Box::new(returns.clone()),
            range: subscript.range,
            node_index: AtomicNodeIndex::NONE,
            callable_shape: parameters.callable_shape.clone(),
        })
}

/// the parameters and return of a `Callable` whose parameter list is written as a tuple. which
/// value is `Callable` is the checker's answer, however it is spelled
fn callable_form_tuple<'a>(
    types: &dyn TypeInfo,
    subscript: &'a ExprSubscript,
) -> Option<(&'a ExprTuple, &'a Expr)> {
    if types.is_callable_form(&subscript.value)
        && let Expr::Tuple(slice_tuple) = subscript.slice.as_ref()
        && !slice_tuple.parenthesized
        && let [Expr::Tuple(params_tuple), returns_expr] = slice_tuple.elts.as_slice()
        && params_tuple.parenthesized
    {
        Some((params_tuple, returns_expr))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use crate::python_passthrough::unchanged;
    use crate::{Config, PythonVersion, transpile};
    use indoc::indoc;

    fn check(input: &str, expected: &str) {
        assert_eq!(
            transpile(input, &Config::test_default()).unwrap(),
            crate::python_passthrough::lazify_expected(expected)
        );
    }

    /// the same, against a target that has PEP 646
    fn check_at(min_version: PythonVersion, input: &str, expected: &str) {
        let config = Config {
            min_version,
            ..Config::test_default()
        };
        assert_eq!(
            transpile(input, &config).unwrap(),
            crate::python_passthrough::lazify_expected(expected)
        );
    }

    #[test]
    fn simple_tuple_annotation() {
        check("a: (int, str)\n", "a: tuple[int, str]\n");
    }

    #[test]
    fn a_parameter_list_keeps_its_comments_and_line_breaks() {
        check_at(
            PythonVersion::PY313,
            indoc! {"
                class A[P: (*: *, **: *)]: ...

                def f(a: A[(
                    int,  # first
                    int?,  # second
                )]): ...
            "},
            indoc! {"
                class A[**P]: ...

                def f(a: A[[
                    int,  # first
                    int | None  # second
                ]]): ...
            "},
        );
    }

    #[test]
    fn a_parameter_list_writes_any_for_what_a_list_has_no_place_for() {
        check_at(
            PythonVersion::PY313,
            indoc! {"
                from typing import Any

                class A[P: (*: *, **: *)]: ...

                def f(a: A[(int, *: *)], b: A[(int, *: int)], c: A[(int, **: *)], d: A[(int, name: str)]): ...
            "},
            indoc! {"
                from typing import Any

                class A[**P]: ...

                def f(a: A[[int, Any]], b: A[[int, Any]], c: A[[int]], d: A[[int, Any]]): ...
            "},
        );
    }

    #[test]
    fn a_walrus_in_a_parameter_list_still_binds() {
        check_at(
            PythonVersion::PY313,
            indoc! {"
                class A[P: (*: *, **: *)]: ...

                v = A[((x := int), str)]
            "},
            indoc! {"
                class A[**P]: ...

                v = A[[(x := int), str]]
            "},
        );
    }

    #[test]
    fn single_element_tuple() {
        check("a: (int,)\n", "a: tuple[int]\n");
    }

    #[test]
    fn a_tuple_under_an_optional() {
        check(
            indoc! {"
                from typing import Callable
                a: (int, str)?
                b: Callable[(int, 1), str]?
                c: list[()]?
                d: (int, Callable[(int, name: str), list[()]?]?)?
                e: Callable[(int, name: (str, 1)), str]
            "},
            indoc! {"
                from typing import Callable, Literal
                a: tuple[int, str] | None
                b: Callable[[int, Literal[1]], str] | None
                c: list[tuple[()]] | None
                d: tuple[int, Callable[[int, str], list[tuple[()]] | None] | None] | None
                e: Callable[[int, tuple[str, Literal[1]]], str]
            "},
        );
    }

    /// a `**` catch-all has no tuple equivalent, and a run of one type alone is the tuple itself
    #[test]
    fn a_lone_variadic_element() {
        check(
            "a: (*args: int, **kwargs: str)\nb: (*: int)\nc: (*: list[(int, 1)])\n",
            indoc! {"
                from typing import Literal
                a: tuple[int, ...]
                b: tuple[int, ...]
                c: tuple[list[tuple[int, Literal[1]]], ...]
            "},
        );
    }

    /// a bare `*A` splices `A` in — python spells that the same way from 3.11,
    /// unlike the `*: T` variadic it shares an AST shape with
    #[test]
    fn unpacked_element() {
        check_at(
            PythonVersion::PY311,
            "a: (int, *A)\n",
            "a: tuple[int, *A]\n",
        );
    }

    /// a star in a subscript is 3.11 grammar, so a `__future__` import cannot
    /// defer it the way it defers an annotation's *evaluation* — below 3.11 the
    /// unpack has to be spelled out
    #[test]
    fn unpacked_element_before_pep_646() {
        check(
            "a: (int, *A)\n",
            indoc! {"
                from typing_extensions import Unpack
                a: tuple[int, Unpack[A]]
            "},
        );
    }

    /// python carries out a star by iterating what it unpacks, and a type alias cannot be
    /// iterated until 3.14, so a starred alias is spelled `Unpack[...]` until then
    #[test]
    fn unpacked_type_alias_before_314() {
        check_at(
            PythonVersion::PY311,
            indoc! {"
                type Pair = (int, str)
                a: (bool, *Pair)
            "},
            indoc! {"
                from typing import Unpack
                from typing_extensions import TypeAliasType
                Pair = TypeAliasType(\"Pair\", tuple[int, str])
                a: tuple[bool, Unpack[Pair]]
            "},
        );
        check_at(
            PythonVersion::PY313,
            indoc! {"
                type Pair = (int, str)
                a: (bool, *Pair)
            "},
            indoc! {"
                from typing import Unpack
                type Pair = tuple[int, str]
                a: tuple[bool, Unpack[Pair]]
            "},
        );
        check_at(
            PythonVersion::PY314,
            indoc! {"
                type Pair = (int, str)
                a: (bool, *Pair)
            "},
            indoc! {"
                type Pair = tuple[int, str]
                a: tuple[bool, *Pair]
            "},
        );
    }

    #[test]
    fn lone_unpacked_element_without_a_comma() {
        check_at(PythonVersion::PY311, "a: (*A)\n", "a: tuple[*A]\n");
    }

    #[test]
    fn lone_unpacked_element_with_a_comma() {
        check_at(PythonVersion::PY311, "a: (*A,)\n", "a: tuple[*A]\n");
    }

    #[test]
    fn nested_tuple() {
        check(
            "a: (int, (str, bytes))\n",
            "a: tuple[int, tuple[str, bytes]]\n",
        );
    }

    /// an element gets the same lowering any other type expression would.
    /// the rewrite replaces the whole tuple, so the dedicated passes' edits
    /// inside it are dropped and the element has to be lowered here instead —
    /// otherwise `float` would keep python's `int | float` reading, `dynamic`
    /// and an intersection would reach the output as basedpython syntax, and a
    /// callable arrow would not be python at all
    #[test]
    fn an_element_is_lowered_like_any_other_type() {
        check(
            "a: (str, float)\n",
            "from ty_extensions import JustFloat\na: tuple[str, JustFloat]\n",
        );
        check(
            "a: (dynamic, int)\n",
            "from typing import Any\na: tuple[Any, int]\n",
        );
        check(
            "a: (A & B, int)\n",
            "from ty_extensions import Intersection\na: tuple[Intersection[A, B], int]\n",
        );
        check(
            "a: (str, (int) -> bytes)\n",
            "from typing import Callable\na: tuple[str, Callable[[int], bytes]]\n",
        );
    }

    #[test]
    fn tuple_in_union() {
        check("a: (int, str) | None\n", "a: tuple[int, str] | None\n");
    }

    /// a `?` on a tuple element lowers inside the `tuple[...]` rendering —
    /// `transform_annotation` doesn't itself handle optionals, so the element
    /// lowering routes through `optional_type`
    #[test]
    fn tuple_element_optional() {
        check("a: (int, str?)\n", "a: tuple[int, str | None]\n");
    }

    #[test]
    fn tuple_in_subscript_slice() {
        check("a: list[(int, str)]\n", "a: list[tuple[int, str]]\n");
    }

    #[test]
    fn subscript_non_parenthesized_tuple_propagated() {
        // dict[str, (int, bytes)] — the `str, (int, bytes)` is an unparenthesized
        // tuple in the slice; only the parenthesized inner tuple should be rewritten
        check(
            "a: dict[str, (int, bytes)]\n",
            "a: dict[str, tuple[int, bytes]]\n",
        );
    }

    #[test]
    fn function_parameter_annotation() {
        check(
            indoc! {"
                def f(x: (int, str)) -> (bool, bytes):
                    pass
            "},
            indoc! {"
                def f(x: tuple[int, str]) -> tuple[bool, bytes]:
                    pass
            "},
        );
    }

    #[test]
    fn value_context_not_rewritten() {
        // Assignment value should NOT be rewritten
        check("a: int = (int, str)\n", "a: int = (int, str)\n");
    }

    #[test]
    fn plain_subscript_unchanged() {
        check("a: list[int]\n", "a: list[int]\n");
    }

    #[test]
    fn non_annotation_tuple_unchanged() {
        // a value-position tuple display is not rewritten into a type
        // expression, and builtin collection literals are not reified
        check("x = (1, 2)\n", "x = (1, 2)\n");
    }

    #[test]
    fn tuple_union_with_literal() {
        check(
            "a: (int, str) | 1\n",
            indoc! {"
                from typing import Literal
                a: tuple[int, str] | Literal[1]
            "},
        );
    }

    #[test]
    fn literal_union_with_tuple() {
        check(
            "a: 1 | (int, str)\n",
            indoc! {"
                from typing import Literal
                a: Literal[1] | tuple[int, str]
            "},
        );
    }

    #[test]
    fn subscript_slice_with_tuple_and_literal() {
        check(
            "a: dict[(int, str), 1]\n",
            indoc! {"
                from typing import Literal
                a: dict[tuple[int, str], Literal[1]]
            "},
        );
    }

    #[test]
    fn python_tuple_unchanged() {
        unchanged("a: (int, str)\n");
    }

    #[test]
    fn variadic_tuple_annotation() {
        // `*: T` in a tuple type expands to `*tuple[T, ...]` so the tuple
        // can hold zero+ values of T after the leading positional fields
        check_at(
            PythonVersion::PY311,
            "b: (int, *: str)\n",
            "b: tuple[int, *tuple[str, ...]]\n",
        );
        check(
            "b: (int, *: str)\n",
            indoc! {"
                from typing_extensions import Unpack
                b: tuple[int, Unpack[tuple[str, ...]]]
            "},
        );
    }

    #[test]
    fn named_variadic_tuple_annotation() {
        // `*name: T` in a tuple type behaves the same as `*: T` — the name
        // is metadata for callable-parameter use and has no effect on tuple
        // type semantics
        check_at(
            PythonVersion::PY311,
            "b: (int, *args: str)\n",
            "b: tuple[int, *tuple[str, ...]]\n",
        );
    }

    #[test]
    fn unpacked_variadic_tuple_annotation() {
        // `*: *A` — the variadic's annotation is itself an unpack, so it names the whole
        // run of fields rather than typing each one. python spells that the same way
        check_at(PythonVersion::PY311, "a: (*: *A)\n", "a: tuple[*A]\n");
        check_at(
            PythonVersion::PY311,
            "b: (int, *: *A)\n",
            "b: tuple[int, *A]\n",
        );
        check_at(
            PythonVersion::PY311,
            "c: (*args: *A, str)\n",
            "c: tuple[*A, str]\n",
        );
    }

    #[test]
    fn unpacked_variadic_tuple_annotation_before_pep_646() {
        check(
            "a: (*: *A)\n",
            indoc! {"
                from typing_extensions import Unpack
                a: tuple[Unpack[A]]
            "},
        );
    }

    #[test]
    fn mixed_marker_tuple_annotation() {
        // `(int, /, name: str)` — `/` is a positional-only marker that has
        // no tuple-type meaning, so it's dropped. named field's type
        // becomes a positional in the tuple
        check("c: (int, /, name: str)\n", "c: tuple[int, str]\n");
    }

    #[test]
    fn kwargs_dropped_in_tuple_annotation() {
        // `**name: T` (kwargs catch-all) has no positional tuple equivalent
        // and is dropped entirely
        check("d: (int, **kw: str)\n", "d: tuple[int]\n");
    }

    #[test]
    fn callable_with_tuple_params() {
        // tuple-as-parameters: `Callable[(int, str), R]` → `Callable[[int,
        // str], R]` since Callable expects a list of types
        check(
            "from typing import Callable\na: Callable[(int, str), int]\n",
            "from typing import Callable\na: Callable[[int, str], int]\n",
        );
    }

    /// `Callable` is recognised by what the name is bound to, so an alias and a
    /// reassignment read their tuple as the parameter list too
    #[test]
    fn callable_under_another_name_reads_its_tuple_as_parameters() {
        check(
            indoc! {"
                import typing
                from typing import Callable as Fn
                C = typing.Callable
                a: Fn[(int, str), bool]
                b: C[(int, str), bool]
            "},
            indoc! {"
                import typing
                from typing import Callable as Fn
                C = typing.Callable
                a: Fn[[int, str], bool]
                b: C[[int, str], bool]
            "},
        );
    }

    #[test]
    fn collections_abc_callable_reads_its_tuple_as_parameters() {
        check(
            "from collections.abc import Callable\na: Callable[(int, str), bool]\n",
            "from collections.abc import Callable\na: Callable[[int, str], bool]\n",
        );
    }

    /// a class of the program's own that happens to be named `Callable` is an
    /// ordinary generic, whose tuple argument is a tuple type
    #[test]
    fn a_class_named_callable_keeps_its_tuple_argument() {
        check(
            indoc! {"
                class Callable[A, B]: ...
                a: Callable[(int, str), bool]
            "},
            indoc! {"
                from typing import TypeVar, Generic
                _A = TypeVar(\"_A\")
                _B = TypeVar(\"_B\")
                class Callable(Generic[_A, _B]): ...
                a: Callable[tuple[int, str], bool]
            "},
        );
    }

    #[test]
    fn callable_with_variadic_tuple_params() {
        // a `Callable` list has no place for `*: T`, so the type is written as the arrow is
        let callable =
            transpile("b: Callable[(int, *: str), int]\n", &Config::test_default()).unwrap();
        assert!(
            callable.contains("def __call__(self, _0: \"int\", *args: \"str\") -> \"int\": ..."),
            "{callable}"
        );
    }

    #[test]
    fn callable_with_marked_tuple_params() {
        // `/` and named fields collapse to bare positional types in the
        // Callable list
        check(
            "from typing import Callable\nc: Callable[(int, /, name: str), int]\n",
            "from typing import Callable\nc: Callable[[int, str], int]\n",
        );
    }

    #[test]
    fn empty_tuple_type_preserved() {
        // `tuple[()]` is the only spelling of the empty-tuple type;
        // rewriting `()` to `tuple[]` would emit invalid syntax.
        check("a: tuple[()] = ()\n", "a: tuple[()] = ()\n");
    }

    #[test]
    fn type_application_in_call_arg() {
        // `reveal_type(list[(int, str)])` — the subscript is a type application;
        // the tuple literal inside its slice should still lower to `tuple[...]`
        check(
            "reveal_type(list[(int, str)])\n",
            "reveal_type(list[tuple[int, str]])\n",
        );
    }

    #[test]
    fn type_application_in_assignment_value() {
        // `x = list[(int, str)]` — value-position type application
        check("x = list[(int, str)]\n", "x = list[tuple[int, str]]\n");
    }

    #[test]
    fn runtime_subscript_not_rewritten() {
        // `x[1, 2]` where x is a runtime value (unresolved name) must stay as-is
        check(
            "def f(x):\n    x[(int, str)]\n",
            "def f(x):\n    x[(int, str)]\n",
        );
    }

    #[test]
    fn empty_parenthesized_tuple_in_annotation_lowers() {
        // `a: ()` is shorthand for the empty-tuple type. without rewriting it
        // we'd leave `()` raw in python output, which is invalid as an annotation
        check("a: () = ()\n", "a: tuple[()] = ()\n");
    }

    #[test]
    fn an_empty_tuple_slice_is_the_empty_tuple_where_a_parameter_takes_one_argument() {
        for (source, written) in [
            ("class A[T]: ...\na = A[()]\n", "a = A[tuple[()]]\n"),
            ("class A[T]: ...\nb: A[()]\n", "b: A[tuple[()]]\n"),
            (
                "class A[T, U = int]: ...\na = A[()]\n",
                "a = A[tuple[()]]\n",
            ),
            ("class V[T, *Ts]: ...\na = V[()]\n", "a = V[tuple[()]]\n"),
            ("a = list[()]\n", "a = list[tuple[()]]\n"),
            ("type X[T] = list[T]\na = X[()]\n", "a = X[tuple[()]]\n"),
            (
                "def f[T]() -> object:\n    return T\na = f[()]()\n",
                "a = f[tuple[()]]()\n",
            ),
        ] {
            let config = Config {
                min_version: PythonVersion::PY314,
                ..Config::test_default()
            };
            let out = crate::transpile(source, &config).unwrap();
            assert!(out.contains(written), "{source}\n{out}");
        }
    }

    #[test]
    fn an_empty_tuple_slice_is_no_arguments_where_a_parameter_takes_a_run_of_them() {
        for (source, written) in [
            ("class V[*Ts]: ...\na = V[()]\n", "a = V[()]\n"),
            ("a = tuple[()]\n", "a = tuple[()]\n"),
            ("class K[**P]: ...\nb: K[()]\n", "b: K[[]]\n"),
        ] {
            let config = Config {
                min_version: PythonVersion::PY314,
                ..Config::test_default()
            };
            let out = crate::transpile(source, &config).unwrap();
            assert!(out.contains(written), "{source}\n{out}");
        }
    }
}
