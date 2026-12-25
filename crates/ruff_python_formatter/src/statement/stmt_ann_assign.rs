use ruff_formatter::write;
use ruff_python_ast::helpers::{DeclarationMarker, DeclarationMarkerKind, word_token_ranges};
use ruff_python_ast::{Expr, StmtAnnAssign};
use ruff_text_size::{Ranged, TextRange};

use crate::expression::is_splittable_expression;
use crate::expression::parentheses::{NeedsParentheses, OptionalParentheses, Parentheses};
use crate::prelude::*;
use crate::statement::assignment_alignment::AssignmentPadding;
use crate::statement::stmt_assign::{
    AnyAssignmentOperator, AnyBeforeOperator, FormatStatementsLastExpression,
};
use crate::statement::stmt_class_def::FormatDecorators;
use crate::statement::trailing_semicolon;

#[derive(Default)]
pub struct FormatStmtAnnAssign;

/// ` = <value>`, the tail the basedpython surface forms share, padded so that the
/// `=` lines up with the surrounding assignments
struct AssignedValue<'a> {
    value: &'a Expr,
    padding: AssignmentPadding,
}

fn assigned_value(value: &Expr, padding: AssignmentPadding) -> AssignedValue<'_> {
    AssignedValue { value, padding }
}

impl Format<PyFormatContext<'_>> for AssignedValue<'_> {
    fn fmt(&self, f: &mut PyFormatter) -> FormatResult<()> {
        write!(
            f,
            [
                space(),
                AnyAssignmentOperator::assign(self.padding),
                space(),
                self.value.format()
            ]
        )
    }
}

/// the declaration marker the parser wrote as `ann`, of `kind`, with the type it carries.
/// [`DeclarationMarker::of`] tells it from an annotation the author spelled the same way
#[expect(
    clippy::option_option,
    reason = "no marker of `kind`, then a marker with or without the type it declares"
)]
fn declaration_marker(ann: &Expr, kind: DeclarationMarkerKind) -> Option<Option<&Expr>> {
    DeclarationMarker::of(ann)
        .and_then(|(marker, declared)| (marker.kind == kind).then_some(declared))
}

/// detect a synthetic basedpython `let` annotation: returns `None` for bare `__let__`,
/// or `Some(type_expr)` for the typed form `__let__[T]`
#[allow(clippy::option_option)]
fn synthetic_let(ann: &Expr) -> Option<Option<&Expr>> {
    declaration_marker(ann, DeclarationMarkerKind::Let)
}

/// detect a synthetic basedpython `final` annotation, produced by the parser for
/// `final x: T`, modifier chains like `final override x: T` and `class let x [: T]`:
/// returns `Some(None)` for the bare `__final__` of a `class let` that states no type, or
/// `Some(type_expr)` for `__final__[T]`
#[expect(
    clippy::option_option,
    reason = "a marker with no type is not the same as no marker"
)]
fn synthetic_final(ann: &Expr) -> Option<Option<&Expr>> {
    declaration_marker(ann, DeclarationMarkerKind::Final)
}

/// whether `ann` is the synthetic class variable marker of `[visibility] class NAME = value`
fn synthetic_classvar(ann: &Expr) -> bool {
    declaration_marker(ann, DeclarationMarkerKind::ClassVar)
        .is_some_and(|declared| declared.is_none())
}

/// the keywords written in a range of the source, each followed by one space.
///
/// Every declaration form the parser rewrites into a marker keeps its keywords only in the source —
/// `let`, `final override`, `context let` — and there is no other record of the order they were
/// written in. A line continuation between two of them is layout, and is not written
#[derive(Clone, Copy)]
struct DeclarationKeywords(TextRange);

impl DeclarationKeywords {
    /// the keywords of `item`, between its decorators and the name it binds. `None` if it has none
    fn of(item: &StmtAnnAssign, target: &Expr, source: &str) -> Option<Self> {
        // a decorated binding's statement begins at its first decorator, and the decorators
        // are written separately above — the keywords are only what follows the last of them
        let start = item
            .decorator_list
            .last()
            .map_or(item.range().start(), Ranged::end);
        let range = TextRange::new(start, target.start().max(start));
        word_token_ranges(source, range).next()?;
        Some(Self(range))
    }
}

impl Format<PyFormatContext<'_>> for DeclarationKeywords {
    fn fmt(&self, f: &mut PyFormatter) -> FormatResult<()> {
        let source = f.context().source();
        for keyword in word_token_ranges(source, self.0) {
            write!(f, [source_text_slice(keyword), space()])?;
        }
        Ok(())
    }
}

/// detect a synthetic basedpython annotation marker name (classvar / newtype / sentinel). the
/// parser writes each with an `Invalid` context, which an annotation the author wrote never has
fn synthetic_marker(ann: &Expr) -> Option<&'static str> {
    if synthetic_classvar(ann) {
        return Some("class");
    }
    let Expr::Name(n) = ann else {
        return None;
    };
    if !n.is_invalid() {
        return None;
    }
    match n.id.as_str() {
        "__newtype__" => Some("newtype"),
        "__sentinel__" => Some("sentinel"),
        _ => None,
    }
}

/// detect a synthetic basedpython no-op modifier annotation — produced by the
/// parser for `abstract a: T`, `private a: T`, `public a: T`, `export a: T`, and
/// any other modifier chain that carries no meaning to ty (`override a: T`).
/// Mirrors [`synthetic_final`]: the annotation is `Subscript(Name(<marker>), T)`,
/// the surface keyword text lives at the marker's range, and the type is the slice
fn synthetic_modifier_annot(ann: &Expr) -> Option<(DeclarationKeywords, &Expr)> {
    let (marker, Some(declared)) = DeclarationMarker::of(ann)? else {
        return None;
    };
    if !matches!(
        marker.kind,
        DeclarationMarkerKind::Annot | DeclarationMarkerKind::ClassVarAnnot
    ) {
        return None;
    }
    let Expr::Subscript(s) = ann else {
        return None;
    };
    Some((DeclarationKeywords(s.value.range()), declared))
}

/// detect the synthetic marker the parser emits for a declaration keyword on an
/// unannotated assignment — `var a = 1`, `override a = 1`, `final override a = 1`.
/// the annotation is a bare `Name("__modifier_assign__")` whose range spans the
/// surface keyword prefix, so the keywords are recovered from the source
fn synthetic_modifier_assign(ann: &Expr) -> Option<DeclarationKeywords> {
    declaration_marker(ann, DeclarationMarkerKind::Assign)?;
    Some(DeclarationKeywords(ann.range()))
}

impl FormatNodeRule<StmtAnnAssign> for FormatStmtAnnAssign {
    fn fmt_fields(&self, item: &StmtAnnAssign, f: &mut PyFormatter) -> FormatResult<()> {
        let StmtAnnAssign {
            range: _,
            node_index: _,
            target,
            annotation,
            value,
            simple: _,
            decorator_list,
            // the `context` keyword is one of the keywords that the marker paths below
            // write from the source, so nothing extra is written for it here
            is_context: _,
        } = item;

        let comments = f.context().comments().clone();

        // basedpython: a binding may carry decorators, which are written above it
        // exactly as they are on a `def`
        FormatDecorators {
            decorators: decorator_list,
            leading_definition_comments: comments.dangling(item),
        }
        .fmt(f)?;

        let padding = AssignmentPadding::of(item.start(), f.context());

        // basedpython synthetic annotations — format back to the surface syntax
        if let Some(type_ann) = synthetic_let(annotation) {
            // `[modifiers] let NAME [: T] [= v]` — the keywords are written from the
            // source, so a sibling modifier (`context let`, `private let`) survives
            match DeclarationKeywords::of(item, target, f.context().source()) {
                Some(keywords) => keywords.fmt(f)?,
                None => write!(f, [token("let"), space()])?,
            }
            target.format().fmt(f)?;
            if let Some(t) = type_ann {
                write!(f, [token(":"), space(), t.format()])?;
            }
            if let Some(v) = value {
                assigned_value(v, padding).fmt(f)?;
            }
            return Ok(());
        }
        if f.options().is_basedpython()
            && let Some(type_ann) = synthetic_final(annotation)
            && let Some(keywords) = DeclarationKeywords::of(item, target, f.context().source())
        {
            // `[modifiers] final [modifiers] NAME: T [= v]`, `class let NAME [: T] [= v]` —
            // the keywords are written from the source (they may carry a stripped sibling
            // modifier, e.g. `final override`), then the recovered type
            write!(f, [keywords, target.format()])?;
            if let Some(t) = type_ann {
                write!(f, [token(":"), space(), t.format()])?;
            }
            if let Some(v) = value {
                assigned_value(v, padding).fmt(f)?;
            }
            return Ok(());
        }
        if f.options().is_basedpython()
            && let Some(keywords) = synthetic_modifier_assign(annotation)
        {
            // `<keyword chain> <target> = <value>` — the keywords are
            // written from the source; the statement carries no annotation
            write!(f, [keywords, target.format()])?;
            if let Some(v) = value {
                assigned_value(v, padding).fmt(f)?;
            }
            return Ok(());
        }
        if f.options().is_basedpython()
            && synthetic_classvar(annotation)
            && let Some(keywords) = DeclarationKeywords::of(item, target, f.context().source())
        {
            // `[visibility] class [var] NAME = value` — the keywords are written
            // from the source, so a visibility keyword ahead of `class`
            // survives the round trip
            write!(f, [keywords, target.format()])?;
            if let Some(v) = value {
                assigned_value(v, padding).fmt(f)?;
            }
            return Ok(());
        }
        if let Some(keyword) = synthetic_marker(annotation) {
            write!(f, [text(keyword), space(), target.format()])?;
            if let Some(v) = value {
                assigned_value(v, padding).fmt(f)?;
            }
            return Ok(());
        }
        if f.options().is_basedpython()
            && let Some((keywords, type_ann)) = synthetic_modifier_annot(annotation)
        {
            // `<modifier> <target>: <T> [= value]` — the keywords are written
            // from the source (they may be a chain, e.g. `private override`), then the declared type
            write!(
                f,
                [
                    keywords,
                    target.format(),
                    token(":"),
                    space(),
                    type_ann.format()
                ]
            )?;
            if let Some(v) = value {
                assigned_value(v, padding).fmt(f)?;
            }
            return Ok(());
        }

        let annotation_parentheses = annotation
            .as_ref()
            .needs_parentheses(item.into(), f.context());

        write!(f, [target.format(), token(":"), space()])?;

        if let Some(value) = value {
            if annotation_parentheses != OptionalParentheses::Always
                && is_splittable_expression(annotation, f.context())
            {
                FormatStatementsLastExpression::RightToLeft {
                    before_operator: AnyBeforeOperator::Expression(annotation),
                    operator: AnyAssignmentOperator::assign(padding),
                    value,
                    statement: item.into(),
                }
                .fmt(f)?;
            } else {
                // Remove unnecessary parentheses around the annotation if the parenthesize long type hints preview style is enabled.
                // Ensure we keep the parentheses if the annotation has any comments.
                let parentheses = if comments.has_leading(annotation.as_ref())
                    || comments.has_trailing(annotation.as_ref())
                    || annotation_parentheses == OptionalParentheses::Always
                {
                    Parentheses::Always
                } else {
                    Parentheses::Never
                };

                annotation.format().with_options(parentheses).fmt(f)?;

                write!(
                    f,
                    [
                        space(),
                        AnyAssignmentOperator::assign(padding),
                        space(),
                        FormatStatementsLastExpression::left_to_right(value, item)
                    ]
                )?;
            }
        } else if annotation_parentheses == OptionalParentheses::Always {
            annotation
                .format()
                .with_options(Parentheses::Always)
                .fmt(f)?;
        } else {
            // Parenthesize the value and inline the comment if it is a "simple" type annotation, similar
            // to what we do with the value.
            // ```python
            // class Test:
            //     safe_age: (
            //         Decimal  #  the user's age, used to determine if it's safe for them to use ruff
            //     )
            // ```
            FormatStatementsLastExpression::left_to_right(annotation, item).fmt(f)?;
        }

        if f.options().source_type().is_ipynb()
            && f.context().node_level().is_last_top_level_statement()
            && target.is_name_expr()
            && trailing_semicolon(item.into(), f.context().source()).is_some()
        {
            token(";").fmt(f)?;
        }

        Ok(())
    }
}
