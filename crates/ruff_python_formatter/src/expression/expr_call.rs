use ruff_formatter::{FormatRuleWithOptions, write};
use ruff_python_ast::AnyNodeRef;
use ruff_python_ast::token::parentheses_iterator;
use ruff_python_ast::{Expr, ExprCall};
use ruff_text_size::{Ranged, TextRange};

use crate::comments::{dangling_comments, leading_comments, trailing_comments};
use crate::expression::CallChainLayout;
use crate::expression::parentheses::{NeedsParentheses, OptionalParentheses, Parentheses};
use crate::prelude::*;

#[derive(Default)]
pub struct FormatExprCall {
    call_chain_layout: CallChainLayout,
}

impl FormatRuleWithOptions<ExprCall, PyFormatContext<'_>> for FormatExprCall {
    type Options = CallChainLayout;

    fn with_options(mut self, options: Self::Options) -> Self {
        self.call_chain_layout = options;
        self
    }
}

impl FormatNodeRule<ExprCall> for FormatExprCall {
    fn fmt_fields(&self, item: &ExprCall, f: &mut PyFormatter) -> FormatResult<()> {
        let ExprCall {
            range_start: _,
            node_index: _,
            cast_kind,
            is_string_tag,
            func,
            arguments,
        } = item;

        // basedpython custom string tags parse as a `tag(t"...")` call, but their
        // surface form glues the template straight onto the tag name. render the
        // template from source — it carries no `t` prefix there — or the tag is
        // rewritten into a t-string call that the surface syntax never had
        if *is_string_tag && let [template] = arguments.args.as_ref() {
            func.format().fmt(f)?;
            return source_text_slice(template.range()).fmt(f);
        }

        // basedpython casts parse as a synthetic `cast(<type>, <value>)` call
        // but their surface form is the infix `<value> cast <type>` (static),
        // `<value> cast! <type>` (raises) or `<value> cast? <type>` (yields
        // `None`). render that back rather than the call, or the surface
        // keyword — and with it the operator's runtime semantics — is lost on
        // reformat
        if let Some(cast_kind) = cast_kind
            && let Some((value, operator, target)) = cast_operands(item)
        {
            let comments = f.context().comments().clone();
            let (breaks_before, breaks_after) = cast_breaks(item, f.context());
            let separator = |breaks: bool| {
                format_with(move |f: &mut PyFormatter| {
                    if breaks {
                        hard_line_break().fmt(f)
                    } else {
                        space().fmt(f)
                    }
                })
            };
            return write!(
                f,
                [
                    value.format(),
                    separator(breaks_before),
                    leading_comments(comments.leading(operator)),
                    token(cast_kind.as_str()),
                    trailing_comments(comments.trailing(operator)),
                    separator(breaks_after),
                    target.format()
                ]
            );
        }

        let comments = f.context().comments().clone();
        let dangling = comments.dangling(item);

        let call_chain_layout = self.call_chain_layout.apply_in_node(item, f);

        let fmt_func = format_with(|f: &mut PyFormatter| {
            // Format the function expression.
            if f.context().is_expression_parenthesized(func.into()) {
                func.format().with_options(Parentheses::Always).fmt(f)
            } else {
                match func.as_ref() {
                    Expr::Attribute(expr) => expr
                        .format()
                        .with_options(call_chain_layout.decrement_call_like_count())
                        .fmt(f),
                    Expr::Call(expr) => expr.format().with_options(call_chain_layout).fmt(f),
                    Expr::Subscript(expr) => expr.format().with_options(call_chain_layout).fmt(f),
                    _ => func.format().with_options(Parentheses::Never).fmt(f),
                }
            }?;

            // Format comments between the function and its arguments.
            dangling_comments(dangling).fmt(f)?;

            // Format the arguments.
            arguments.format().fmt(f)
        });

        // Allow to indent the parentheses while
        // ```python
        // g1 = (
        //     queryset.distinct().order_by(field.name).values_list(field_name_flat_long_long=True)
        // )
        // ```
        if call_chain_layout.is_fluent() && self.call_chain_layout == CallChainLayout::Default {
            group(&fmt_func).fmt(f)
        } else {
            fmt_func.fmt(f)
        }
    }
}

/// basedpython: the operands of a cast as they are written, `<value> cast <type>`, with the
/// operator between them
pub(crate) fn cast_operands(call: &ExprCall) -> Option<(&Expr, &Expr, &Expr)> {
    call.cast_kind?;
    match call.arguments.args.as_ref() {
        [target, value] => Some((value, &call.func, target)),
        _ => None,
    }
}

/// basedpython: whether a comment keeps a cast from being written on one line, before its
/// operator and after it
fn cast_breaks(call: &ExprCall, context: &PyFormatContext) -> (bool, bool) {
    let Some((value, operator, target)) = cast_operands(call) else {
        return (false, false);
    };
    let comments = context.comments();
    // a comment inside the target's own parentheses is written there
    let target_start = parentheses_iterator(target.into(), None, context.tokens())
        .last()
        .map_or(target.start(), TextRange::start);
    (
        comments.has_trailing(value) || comments.has_leading(operator),
        comments.has_trailing(operator)
            || comments
                .leading(target)
                .iter()
                .any(|comment| comment.start() < target_start),
    )
}

impl NeedsParentheses for ExprCall {
    fn needs_parentheses(
        &self,
        parent: AnyNodeRef,
        context: &PyFormatContext,
    ) -> OptionalParentheses {
        // a cast is an infix operator, and has no parentheses of its own
        if self.cast_kind.is_some() {
            let (breaks_before, breaks_after) = cast_breaks(self, context);
            return if breaks_before || breaks_after || parent.is_expr_await() {
                OptionalParentheses::Always
            } else {
                OptionalParentheses::Multiline
            };
        }

        if CallChainLayout::from_expression(self.into(), context).is_fluent() {
            OptionalParentheses::Multiline
        } else if context.comments().has_dangling(self) {
            OptionalParentheses::Always
        } else if context.is_expression_parenthesized(self.func.as_ref().into()) {
            OptionalParentheses::Never
        } else {
            self.func.needs_parentheses(self.into(), context)
        }
    }
}
