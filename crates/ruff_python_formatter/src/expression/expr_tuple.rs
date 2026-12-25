use ruff_formatter::{FormatRuleWithOptions, format_args};
use ruff_python_ast::AnyNodeRef;
use ruff_python_ast::helpers::is_top_star_marker;
use ruff_python_ast::{CallableParameterModifiers, Expr, ExprTuple};
use ruff_text_size::{Ranged, TextRange};

use crate::builders::parenthesize_if_expands;
use crate::comments::{leading_comments, trailing_comments};
use crate::expression::parentheses::{
    NeedsParentheses, OptionalParentheses, empty_parenthesized, optional_parentheses, parenthesized,
};
use crate::other::commas::has_trailing_comma;
use crate::prelude::*;
use crate::verbatim::write_verbatim_node;

#[derive(Debug, Clone, Copy, Eq, PartialEq, Default)]
pub enum TupleParentheses {
    /// By default tuples with a single element will include parentheses. Tuples with multiple elements
    /// will parenthesize if the expression expands. This means that tuples will often *preserve*
    /// their parentheses, but this differs from `Preserve` in that we may also *introduce*
    /// parentheses as well.
    #[default]
    Default,

    /// Handle special cases where parentheses are to be preserved.
    ///
    /// Black omits parentheses for tuples inside subscripts except if the tuple is already
    /// parenthesized in the source code.
    /// ```python
    /// x[a, :]
    /// x[a, b:]
    /// x[(a, b):]
    /// ```
    Preserve,

    /// The same as [`Self::Default`] except that it uses [`optional_parentheses`] rather than
    /// [`parenthesize_if_expands`]. This avoids adding parentheses if breaking any containing parenthesized
    /// expression makes the tuple fit.
    ///
    /// Avoids adding parentheses around the tuple because breaking the `sum` call expression is sufficient
    /// to make it fit.
    ///
    /// ```python
    /// return len(self.nodeseeeeeeeee), sum(
    ///     len(node.parents) for node in self.node_map.values()
    /// )
    /// ```
    OptionalParentheses,

    /// Handle the special cases where we don't include parentheses at all.
    ///
    /// Black never formats tuple targets of for loops with parentheses if inside a comprehension.
    /// For example, tuple targets will always be formatted on the same line, except when an element supports
    /// line-breaking in an un-parenthesized context.
    /// ```python
    /// # Input
    /// {k: v for x, (k, v) in this_is_a_very_long_variable_which_will_cause_a_trailing_comma_which_breaks_the_comprehension}
    ///
    /// # Black
    /// {
    ///     k: v
    ///     for x, (
    ///         k,
    ///         v,
    ///     ) in this_is_a_very_long_variable_which_will_cause_a_trailing_comma_which_breaks_the_comprehension
    /// }
    /// ```
    Never,

    /// Handle the special cases where we don't include parentheses if they are not required.
    ///
    /// Normally, black keeps parentheses, but in the case of for loops it formats
    /// ```python
    /// for (a, b) in x:
    ///     pass
    /// ```
    /// to
    /// ```python
    /// for a, b in x:
    ///     pass
    /// ```
    /// Black still does use parentheses in these positions if the group breaks or magic trailing
    /// comma is used.
    ///
    /// Additional examples:
    /// ```python
    /// for (a,) in []:
    /// pass
    /// for a, b in []:
    ///     pass
    /// for a, b in []:  # Strips parentheses
    ///     pass
    /// for (
    ///     aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa,
    ///     b,
    /// ) in []:
    ///     pass
    /// ```
    NeverPreserve,
}

#[derive(Default)]
pub struct FormatExprTuple {
    parentheses: TupleParentheses,
}

impl FormatRuleWithOptions<ExprTuple, PyFormatContext<'_>> for FormatExprTuple {
    type Options = TupleParentheses;

    fn with_options(mut self, options: Self::Options) -> Self {
        self.parentheses = options;
        self
    }
}

impl FormatNodeRule<ExprTuple> for FormatExprTuple {
    fn fmt_fields(&self, item: &ExprTuple, f: &mut PyFormatter) -> FormatResult<()> {
        let ExprTuple {
            elts,
            ctx: _,
            range: _,
            node_index: _,
            parenthesized: is_parenthesized,
            is_anon_named_tuple: _,
            is_anon_named_tuple_value: _,
            callable_shape: _,
            is_parameter_shape: _,
        } = item;

        let comments = f.context().comments().clone();
        let dangling = comments.dangling(item);

        // basedpython: anonymous named tuple type — `(name: T, name: T, ...)`.
        // Always parenthesized; format each `ExprNamed` element as `name: type`.
        if item.is_anon_named_tuple {
            return parenthesized("(", &AnonNamedTupleFields::new(item, ":"), ")")
                .with_dangling_comments(dangling)
                .fmt(f);
        }
        // basedpython: anonymous named tuple value — `(name=expr, ...)`.
        if item.is_anon_named_tuple_value {
            return parenthesized("(", &AnonNamedTupleFields::new(item, "="), ")")
                .with_dangling_comments(dangling)
                .fmt(f);
        }
        // basedpython: Parameters spec — `(int, str, /, name: T)`,
        // `(*: T)`, `(**: T)`, etc. dedicated formatter handles slash/star
        // markers + variadic / kwargs encodings
        if item.has_parameter_shape() {
            return parenthesized("(", &ParameterShapeFields::new(item), ")")
                .with_dangling_comments(dangling)
                .fmt(f);
        }

        // Handle the edge cases of an empty tuple and a tuple with one element
        //
        // there can be dangling comments, and they can be in two
        // positions:
        // ```python
        // a3 = (  # end-of-line
        //     # own line
        // )
        // ```
        // In all other cases comments get assigned to a list element
        match elts.as_slice() {
            [] => empty_parenthesized("(", dangling, ")").fmt(f),
            [single] => match self.parentheses {
                TupleParentheses::Preserve if !is_parenthesized => {
                    ParameterModifiers::of(item, 0).fmt(f)?;
                    single.format().fmt(f)?;
                    // The `TupleParentheses::Preserve` is only set by subscript expression
                    // formatting. With PEP 646, a single element starred expression in the slice
                    // position of a subscript expression is actually a tuple expression. For
                    // example:
                    //
                    // ```python
                    // data[*x]
                    // #    ^^ single element tuple expression without a trailing comma
                    //
                    // data[*x,]
                    // #    ^^^ single element tuple expression with a trailing comma
                    // ```
                    //
                    //
                    // This means that the formatter should only add a trailing comma if there is
                    // one already.
                    if has_trailing_comma(TextRange::new(single.end(), item.end()), f.context()) {
                        token(",").fmt(f)?;
                    }
                    Ok(())
                }
                _ =>
                // A single element tuple always needs parentheses and a trailing comma, except when inside of a subscript
                {
                    parenthesized(
                        "(",
                        &format_args![ParameterModifiers::of(item, 0), single.format(), token(",")],
                        ")",
                    )
                    .with_dangling_comments(dangling)
                    .fmt(f)
                }
            },
            // If the tuple has parentheses, we generally want to keep them. The exception are for
            // loops, see `TupleParentheses::NeverPreserve` doc comment.
            //
            // Unlike other expression parentheses, tuple parentheses are part of the range of the
            // tuple itself.
            _ if *is_parenthesized
                && !(self.parentheses == TupleParentheses::NeverPreserve
                    && dangling.is_empty()) =>
            {
                parenthesized("(", &ExprSequence::new(item), ")")
                    .with_dangling_comments(dangling)
                    .fmt(f)
            }
            _ => match self.parentheses {
                TupleParentheses::Never => {
                    let separator =
                        format_with(|f| group(&format_args![token(","), space()]).fmt(f));
                    f.join_with(separator)
                        .entries(elts.iter().formatted())
                        .finish()
                }
                TupleParentheses::Preserve => group(&ExprSequence::new(item)).fmt(f),
                TupleParentheses::NeverPreserve => {
                    optional_parentheses(&ExprSequence::new(item)).fmt(f)
                }
                TupleParentheses::OptionalParentheses if item.len() == 2 => {
                    optional_parentheses(&ExprSequence::new(item)).fmt(f)
                }
                TupleParentheses::Default | TupleParentheses::OptionalParentheses => {
                    parenthesize_if_expands(&ExprSequence::new(item)).fmt(f)
                }
            },
        }
    }
}

#[derive(Debug)]
struct ExprSequence<'a> {
    tuple: &'a ExprTuple,
}

impl<'a> ExprSequence<'a> {
    const fn new(expr: &'a ExprTuple) -> Self {
        Self { tuple: expr }
    }
}

impl Format<PyFormatContext<'_>> for ExprSequence<'_> {
    fn fmt(&self, f: &mut PyFormatter) -> FormatResult<()> {
        let mut joiner = f.join_comma_separated(self.tuple.end());
        if ParameterModifiers::any_in(self.tuple) {
            for (index, elt) in self.tuple.elts.iter().enumerate() {
                joiner.entry(
                    elt,
                    &format_args![ParameterModifiers::of(self.tuple, index), elt.format()],
                );
            }
        } else {
            joiner.nodes(&self.tuple.elts);
        }
        joiner.finish()
    }
}

/// basedpython: the modifiers a tuple's element was written with where the tuple is a
/// parameter list, `context` ahead of `local` / `once`, as in `W[(str, context level: str)]`.
/// the element's own node starts after them, so they are written ahead of it
#[derive(Clone, Copy)]
struct ParameterModifiers(CallableParameterModifiers);

impl ParameterModifiers {
    fn of(tuple: &ExprTuple, index: usize) -> Self {
        Self(tuple.parameter_modifiers(index))
    }

    fn any_in(tuple: &ExprTuple) -> bool {
        (0..tuple.elts.len()).any(|index| !tuple.parameter_modifiers(index).is_empty())
    }
}

impl Format<PyFormatContext<'_>> for ParameterModifiers {
    fn fmt(&self, f: &mut PyFormatter) -> FormatResult<()> {
        if self.0.is_context {
            ruff_formatter::write!(f, [token("context"), space()])?;
        }
        if !self.0.borrow.is_none() {
            ruff_formatter::write!(f, [token(self.0.borrow.as_str()), space()])?;
        }
        Ok(())
    }
}

#[derive(Debug)]
struct AnonNamedTupleFields<'a> {
    tuple: &'a ExprTuple,
    /// Operator between field name and field expression: `":"` for the
    /// type form (`name: T`), `"="` for the value form (`name=v`).
    sep: &'static str,
}

impl<'a> AnonNamedTupleFields<'a> {
    const fn new(tuple: &'a ExprTuple, sep: &'static str) -> Self {
        Self { tuple, sep }
    }
}

impl Format<PyFormatContext<'_>> for AnonNamedTupleFields<'_> {
    fn fmt(&self, f: &mut PyFormatter) -> FormatResult<()> {
        let mut joiner = f.join_comma_separated(self.tuple.end());
        let sep_token = self.sep;
        // Type form gets a trailing space after `:` (PEP 8); value form does
        // not insert space around `=` (Python keyword-argument convention).
        let needs_space_after = sep_token == ":";
        for (index, elt) in self.tuple.elts.iter().enumerate() {
            let modifiers = ParameterModifiers::of(self.tuple, index);
            // Mixed positional + named: a bare expression is a positional
            // field and renders verbatim. An `Expr::Named` node carries the
            // field name and value with the form-appropriate separator.
            if let Expr::Named(named) = elt {
                let label = format_with(|f| {
                    ruff_formatter::write!(f, [named.target.format(), token(sep_token)])?;
                    if needs_space_after {
                        space().fmt(f)?;
                    }
                    Ok(())
                });
                joiner.entry(elt, &TupleField::new(elt, modifiers, &label));
            } else {
                joiner.entry(elt, &format_args![modifiers, elt.format()]);
            }
        }
        joiner.finish()
    }
}

/// basedpython: a labelled field of a named tuple or of a parameter list, `name: T`, `name=v`,
/// `*: T` or `**name: T`, with the comments of its node
///
/// `label` writes the field up to its value. a comment written before the value has no place in
/// that, so a field holding one is written as it is in the source
struct TupleField<'a, 'ast> {
    field: &'a Expr,
    modifiers: ParameterModifiers,
    label: &'a dyn Format<PyFormatContext<'ast>>,
}

impl<'a, 'ast> TupleField<'a, 'ast> {
    const fn new(
        field: &'a Expr,
        modifiers: ParameterModifiers,
        label: &'a dyn Format<PyFormatContext<'ast>>,
    ) -> Self {
        Self {
            field,
            modifiers,
            label,
        }
    }

    /// the value after the label, which the bare star `*: *` has none of
    fn value(&self) -> Option<&'a Expr> {
        match self.field {
            Expr::Named(named) => Some(&named.value),
            Expr::Starred(starred) if is_top_star_marker(&starred.value) => None,
            Expr::Starred(starred) => match starred.value.as_ref() {
                Expr::Starred(inner) => Some(&inner.value),
                value => Some(value),
            },
            _ => None,
        }
    }

    fn has_comment_before_value(&self, context: &PyFormatContext) -> bool {
        let comments = context.comments();
        let mut label = match self.field {
            Expr::Named(named) => Some(named.target.as_ref()),
            Expr::Starred(starred) => Some(starred.value.as_ref()),
            _ => None,
        };
        let value = self.value();
        while let Some(part) =
            label.filter(|part| !value.is_some_and(|value| std::ptr::eq(value, *part)))
        {
            if comments.has_leading(part)
                || comments.has_dangling(part)
                || comments.has_trailing(part)
            {
                return true;
            }
            label = part.as_starred_expr().map(|starred| starred.value.as_ref());
        }
        comments.has_dangling(self.field)
            || value.is_some_and(|value| {
                comments.has_leading(value) && !context.is_expression_parenthesized(value.into())
            })
    }
}

impl<'ast> Format<PyFormatContext<'ast>> for TupleField<'_, 'ast> {
    fn fmt(&self, f: &mut Formatter<PyFormatContext<'ast>>) -> FormatResult<()> {
        let comments = f.context().comments().clone();
        // a comment after the star of `**  # c` leads the field, and is in it
        let leading = comments.leading(self.field);
        let (before, inside) = leading
            .split_at(leading.partition_point(|comment| comment.start() < self.field.start()));
        ruff_formatter::write!(f, [leading_comments(before), self.modifiers])?;
        if !inside.is_empty() || self.has_comment_before_value(f.context()) {
            for comment in inside {
                comment.mark_formatted();
            }
            write_verbatim_node(self.field, self.field.range(), f)?;
        } else {
            self.label.fmt(f)?;
            if let Some(value) = self.value() {
                value.format().fmt(f)?;
            }
        }
        trailing_comments(comments.trailing(self.field)).fmt(f)
    }
}

/// Formatter for parameter-shape tuples. Handles markers (`/`, `*`),
/// variadic (`*: T` / `*name: T`) encoded as `Expr::Starred` /
/// `Expr::Named(target=Starred(...), value=T)`, and kwargs catch-all
/// (`**: T` / `**name: T`) encoded as `Expr::Starred(Starred(...))` /
/// `Expr::Named(target=Starred(Starred(...)), value=T)`. Markers are
/// re-inserted at their `parameter_slash` / `parameter_star` indices
struct ParameterShapeFields<'a> {
    tuple: &'a ExprTuple,
}

impl<'a> ParameterShapeFields<'a> {
    const fn new(tuple: &'a ExprTuple) -> Self {
        Self { tuple }
    }
}

impl Format<PyFormatContext<'_>> for ParameterShapeFields<'_> {
    fn fmt(&self, f: &mut PyFormatter) -> FormatResult<()> {
        let slash = self.tuple.parameter_slash().map(|i| i as usize);
        let star = self.tuple.parameter_star().map(|i| i as usize);
        let mut joiner = f.join_comma_separated(self.tuple.end());
        for (i, elt) in self.tuple.elts.iter().enumerate() {
            if Some(i) == slash {
                joiner.entry(elt, &format_with(|f| token("/").fmt(f)));
            }
            if Some(i) == star
                && !matches!(elt, Expr::Starred(_))
                && !matches!(elt, Expr::Named(n) if matches!(n.target.as_ref(), Expr::Starred(_)))
            {
                joiner.entry(elt, &format_with(|f| token("*").fmt(f)));
            }
            let modifiers = ParameterModifiers::of(self.tuple, i);
            let label = format_with(|f| match elt {
                Expr::Named(named) => {
                    let (stars, name) = match named.target.as_ref() {
                        Expr::Starred(starred) => match starred.value.as_ref() {
                            // `**name: T`
                            Expr::Starred(inner) => ("**", inner.value.as_ref()),
                            // `*name: T`
                            name => ("*", name),
                        },
                        // `name: T`
                        name => ("", name),
                    };
                    if !stars.is_empty() {
                        token(stars).fmt(f)?;
                    }
                    // the anonymous `*: *Ts` has the empty marker for a name, so there is
                    // nothing to write between the star and the colon
                    if !matches!(name, Expr::Name(name) if name.id.is_empty() && name.ctx.is_invalid())
                    {
                        name.format().fmt(f)?;
                    }
                    ruff_formatter::write!(f, [token(":"), space()])
                }
                // an anonymous variadic whose annotation is the bare star
                // (`*: *`) encodes as `Starred(Starred(Name("")))` — the same
                // outer shape as the kwargs catch-all `**: T`. the empty
                // `Invalid`-context name is unique to the bare-star synthesis,
                // so test for it before reading the shape as a double star
                Expr::Starred(starred) if is_top_star_marker(&starred.value) => {
                    ruff_formatter::write!(f, [token("*"), token(":"), space(), token("*")])
                }
                // `**: T`, and `*: T`
                Expr::Starred(starred) => {
                    let stars = if starred.value.is_starred_expr() {
                        "**"
                    } else {
                        "*"
                    };
                    ruff_formatter::write!(f, [token(stars), token(":"), space()])
                }
                _ => Ok(()),
            });
            if matches!(elt, Expr::Named(_) | Expr::Starred(_)) {
                joiner.entry(elt, &TupleField::new(elt, modifiers, &label));
            } else {
                joiner.entry(elt, &format_args![modifiers, elt.format()]);
            }
        }
        // markers can also appear at the very end (after last elt)
        let after_last = self.tuple.elts.len();
        if Some(after_last) == slash {
            joiner.entry(self.tuple, &format_with(|f| token("/").fmt(f)));
        }
        if Some(after_last) == star {
            joiner.entry(self.tuple, &format_with(|f| token("*").fmt(f)));
        }
        joiner.finish()
    }
}

impl NeedsParentheses for ExprTuple {
    fn needs_parentheses(
        &self,
        _parent: AnyNodeRef,
        _context: &PyFormatContext,
    ) -> OptionalParentheses {
        OptionalParentheses::Never
    }
}
