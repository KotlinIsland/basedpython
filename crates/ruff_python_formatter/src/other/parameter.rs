use crate::comments::{leading_comments, trailing_comments};
use crate::pattern::maybe_parenthesize_pattern;
use crate::prelude::*;
use crate::verbatim::write_verbatim_node;
use ruff_python_ast::Parameter;
use ruff_python_ast::helpers::parameter_modifiers;
use ruff_text_size::{Ranged, TextRange, TextSize};

#[derive(Default)]
pub struct FormatParameter;

impl FormatNodeRule<Parameter> for FormatParameter {
    fn fmt_fields(&self, item: &Parameter, f: &mut PyFormatter) -> FormatResult<()> {
        let Parameter {
            range: _,
            node_index: _,
            name,
            pattern,
            annotation,
            is_context,
            is_some,
            // the modifiers are written from the source below
            borrow: _,
        } = item;

        if *is_context {
            token("context").fmt(f)?;
            space().fmt(f)?;
        }

        // basedpython `local` / `once` lifetime modifiers: `borrow` records only
        // the one that wins, and `once local` writes both, so re-emit each from
        // the source span between the parameter's start and its name
        for strip_range in &parameter_modifiers(f.context().source(), item).strip_ranges {
            // a strip range spans the keyword plus the whitespace up to the next
            // token; emit the keyword alone and normalise the separator
            let keyword_len = TextSize::of(f.context().source()[*strip_range].trim_end());
            source_text_slice(TextRange::at(strip_range.start(), keyword_len)).fmt(f)?;
            space().fmt(f)?;
        }

        // basedpython: a destructuring parameter writes a pattern where the name
        // would be; `name` is the synthetic binder holding the argument it matches
        match pattern {
            Some(pattern) => maybe_parenthesize_pattern(pattern, item).fmt(f)?,
            None => name.format().fmt(f)?,
        }

        if let Some(annotation) = annotation.as_deref() {
            token(":").fmt(f)?;

            // the parentheses of a bound, `some (A | B)`, are left out
            if f.context().comments().has_leading(annotation)
                && (*is_some || !f.context().is_expression_parenthesized(annotation.into()))
            {
                hard_line_break().fmt(f)?;
            } else {
                space().fmt(f)?;
            }

            // basedpython `some T`: the parser repoints the annotation at the synthesized hole,
            // so the written bound survives only as that node's range — read it back rather than
            // formatting the reference, which would print the parameter's own name
            if *is_some {
                let comments = f.context().comments().clone();
                leading_comments(comments.leading(annotation)).fmt(f)?;
                token("some").fmt(f)?;
                space().fmt(f)?;
                write_verbatim_node(annotation, annotation.range(), f)?;
                trailing_comments(comments.trailing(annotation)).fmt(f)?;
            } else {
                annotation.format().fmt(f)?;
            }
        }

        Ok(())
    }
}
