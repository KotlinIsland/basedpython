//! Reverse-style normalization for type subscripts:
//!   `dict[(int, str)]` → `dict[int, str]`
//!
//! When a type subscript's slice is a parenthesized tuple, strip the parens.
//! Both forms parse to the same AST, but basedpython's preferred surface form
//! omits the redundant parentheses.
//!
//! Value-context subscripts are left alone: basedpython's forward direction
//! no longer rewrites runtime tuple-keyed subscripts (the rewrite was
//! shelved — see `docs/basedpython/features/` for the active feature list),
//! so there is nothing to reverse on the value side.
//!
//! The parentheses around a `ParamSpec`'s parameter list are not redundant: python reads
//! `A[int, str]` as `A[[int, str]]` where the `ParamSpec` is the only type parameter, and
//! basedpython writes that list as `A[(int, str)]`, so they are added rather than stripped.

use std::collections::{BTreeMap, HashMap};

use ruff_db::parsed::parsed_module;
use ruff_diagnostics::{Edit, Fix};
use ruff_python_ast::helpers::any_over_expr;
use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{Expr, ExprSubscript, Stmt};
use ruff_python_trivia::{SimpleTokenKind, SimpleTokenizer};
use ruff_text_size::{Ranged, TextRange, TextSize};
use ty_python_semantic::{PythonParameterList, SemanticModel};

use crate::make_in_memory_python_db;
use crate::type_info::{TypeInfo, trailing_name};

/// how python reads each subscript of `source` that gives a parameter list to a generic whose only
/// type parameter is a `ParamSpec`, by the range of the subscript. the rest of the reverse
/// direction reads `source` as the basedpython it is becoming, where `A[int, str]` is two type
/// arguments.
///
/// the checker infers nothing inside the argument of `A[A[int]]`, and everything inside the list
/// python reads it as, `A[[A[int]]]`. so where a bare argument holds a subscript, the source is
/// read again with that list written out
pub(crate) fn python_parameter_lists(source: &str) -> HashMap<TextRange, PythonParameterList> {
    let mut found = HashMap::default();
    let mut brackets = ListBrackets::default();
    loop {
        let written = brackets.written_into(source);
        let (db, file) = make_in_memory_python_db(&written);
        let program_file = ty_python_semantic::Db::program_file(&db, file);
        let module = parsed_module(&db, program_file.python_file(&db)).load(&db);
        let mut lists = ParameterLists {
            source: &written,
            model: &SemanticModel::new(&db, program_file),
            brackets: &brackets,
            found: &mut found,
            unread: Vec::new(),
        };
        lists.visit_body(module.suite());
        let unread = lists.unread;
        if unread.is_empty() {
            return found;
        }
        for (open, close) in unread {
            brackets.0.insert(open, '[');
            brackets.0.insert(close, ']');
        }
    }
}

/// the brackets written into a source, each before the offset it is at in the source
#[derive(Default)]
struct ListBrackets(BTreeMap<TextSize, char>);

impl ListBrackets {
    fn written_into(&self, source: &str) -> String {
        let mut written = String::with_capacity(source.len() + self.0.len());
        let mut copied = 0;
        for (&offset, &bracket) in &self.0 {
            written.push_str(&source[copied..usize::from(offset)]);
            written.push(bracket);
            copied = usize::from(offset);
        }
        written.push_str(&source[copied..]);
        written
    }

    /// the offset in the source of what is at `offset` in the text the brackets are written into
    fn source_offset(&self, offset: TextSize) -> TextSize {
        // each bracket is written after the ones before it
        let written_before = (0..)
            .zip(self.0.keys())
            .take_while(|&(index, &bracket)| bracket + TextSize::from(index) < offset)
            .count();
        TextSize::try_from(usize::from(offset) - written_before).unwrap_or(offset)
    }
}

struct ParameterLists<'a, 'db> {
    source: &'a str,
    model: &'a SemanticModel<'db>,
    brackets: &'a ListBrackets,
    found: &'a mut HashMap<TextRange, PythonParameterList>,
    /// where the brackets go of each bare list the checker did not infer the inside of
    unread: Vec<(TextSize, TextSize)>,
}

impl Visitor<'_> for ParameterLists<'_, '_> {
    fn visit_expr(&mut self, expr: &Expr) {
        if let Expr::Subscript(subscript) = expr
            && let Some(list) = self.model.python_parameter_list(subscript)
        {
            let source_offset = |offset| self.brackets.source_offset(offset);
            let range = TextRange::new(
                source_offset(subscript.start()),
                source_offset(subscript.end()),
            );
            // a list that was bare stays so once its brackets are written
            if self.found.get(&range) != Some(&PythonParameterList::Bare) {
                self.found.insert(range, list);
                if list == PythonParameterList::Bare
                    && any_over_expr(&subscript.slice, &Expr::is_subscript_expr)
                    && let Some(open) = opening_bracket(subscript, self.source)
                {
                    self.unread
                        .push((source_offset(open.end()), range.end() - TextSize::from(1)));
                }
            }
        }
        walk_expr(self, expr);
    }
}

/// the `[` of `subscript`, which stands in `source`
fn opening_bracket(subscript: &ExprSubscript, source: &str) -> Option<TextRange> {
    SimpleTokenizer::starts_at(subscript.value.end(), source)
        .skip_trivia()
        .find(|token| token.kind() == SimpleTokenKind::LBracket)
        .map(|token| token.range())
}

pub(crate) struct SubscriptReverse<'src> {
    source: &'src str,
    types: &'src dyn TypeInfo,
    parameter_lists: HashMap<TextRange, PythonParameterList>,
    pub(crate) edits: Vec<Fix>,
}

impl<'src> SubscriptReverse<'src> {
    /// `parameter_lists` is what [`python_parameter_lists`] finds in `source`
    pub(crate) fn new(
        source: &'src str,
        types: &'src dyn TypeInfo,
        parameter_lists: HashMap<TextRange, PythonParameterList>,
    ) -> Self {
        Self {
            source,
            types,
            parameter_lists,
            edits: Vec::new(),
        }
    }

    /// `A[int, str]` → `A[(int, str)]` and `A[int]` → `A[(int,)]`. only the brackets are
    /// rewritten, so whatever reverses inside the list still does
    fn parenthesize_parameters(&mut self, subscript: &ExprSubscript) {
        let Some(open) = opening_bracket(subscript, self.source) else {
            return;
        };
        // a tuple without parentheses has a comma already
        let close = if subscript.slice.is_tuple_expr() {
            ")]"
        } else {
            ",)]"
        };
        let closing_bracket = TextRange::new(subscript.end() - TextSize::from(1), subscript.end());
        self.edits.push(Fix::safe_edit(Edit::range_replacement(
            "[(".to_owned(),
            open,
        )));
        self.edits.push(Fix::safe_edit(Edit::range_replacement(
            close.to_owned(),
            closing_bracket,
        )));
    }

    fn is_type_subscript(&self, value: &Expr) -> bool {
        trailing_name(value).is_some() && self.types.subscript_is_type_context(value)
    }
}

impl<'ast> Visitor<'ast> for SubscriptReverse<'_> {
    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &'ast Expr) {
        if let Expr::Subscript(s) = expr
            && let Some(list) = self.parameter_lists.get(&s.range())
        {
            if *list == PythonParameterList::Bare {
                self.parenthesize_parameters(s);
            }
        } else if let Expr::Subscript(s) = expr
            && self.is_type_subscript(&s.value)
            && let Expr::Tuple(t) = s.slice.as_ref()
            && t.parenthesized
            && !t.elts.is_empty()
        {
            // Strip exactly one outer paren on each side of the tuple's range.
            let outer = t.range();
            let inner_start = outer.start() + TextSize::from(1);
            let inner_end = outer.end() - TextSize::from(1);
            let inner = self.source[usize::from(inner_start)..usize::from(inner_end)].to_owned();
            self.edits
                .push(Fix::safe_edit(Edit::range_replacement(inner, outer)));
        }
        walk_expr(self, expr);
    }
}

#[cfg(test)]
mod tests {
    use crate::{Config, reverse_transpile};

    fn check(input: &str, expected: &str) {
        assert_eq!(
            reverse_transpile(input, &Config::test_default()).unwrap(),
            expected
        );
    }

    #[test]
    fn dict_with_paren_tuple() {
        check("a: dict[(int, str)]\n", "a: dict[int, str]\n");
    }

    #[test]
    fn list_with_paren_tuple() {
        // `list[(int,)]` is unusual but the rule applies the same way.
        check(
            "a: tuple[(int, str, float)]\n",
            "a: tuple[int, str, float]\n",
        );
    }

    #[test]
    fn already_unparenthesized_unchanged() {
        check("a: dict[int, str]\n", "a: dict[int, str]\n");
    }

    #[test]
    fn bare_parameter_list_is_parenthesized() {
        let declaration = "class A[**P]: ...\n";
        let reversed = "class A[P: (...)]\n";
        for (python, basedpython) in [
            ("A[int, str]", "A[(int, str)]"),
            ("A[int]", "A[(int,)]"),
            ("A[int,]", "A[(int,)]"),
            ("A[list[int]]", "A[(list[int],)]"),
            ("A[int | str]", "A[(int | str,)]"),
            // what is inside the list reverses too, at either end of it
            ("A[int | None, str | None]", "A[(int?, str?)]"),
            ("A[A[int], A[str]]", "A[(A[(int,)], A[(str,)])]"),
            ("A[int, str] | None", "A[(int, str)]?"),
            // each of these is a parameter list as it stands
            ("A[(int, str)]", "A[(int, str)]"),
            ("A[[int, str]]", "A[[int, str]]"),
            ("A[...]", "A[dynamic]"),
            // `*T` in basedpython's list is any number of `T`
            ("A[*tuple[int, str]]", "A[*(int, str)]"),
        ] {
            check(
                &format!("{declaration}x: {python}\n"),
                &format!("{reversed}x: {basedpython}\n"),
            );
        }
    }

    #[test]
    fn a_param_spec_given_whole_is_not_parenthesized() {
        check(
            "class A[**P]: ...\ndef f[**Q](a: A[Q]): ...\n",
            "class A[P: (...)]\ndef f[Q: (...)](a: A[Q]): ...\n",
        );
        check(
            "from typing import Concatenate\nclass A[**P]: ...\ndef f[**Q](a: A[Concatenate[int, Q]]): ...\n",
            "from typing import Concatenate\nclass A[P: (...)]\ndef f[Q: (...)](a: A[Concatenate[int, Q]]): ...\n",
        );
    }

    /// python reads `A[Q,]` as `A[Q]`, so a list with a comma after it is still one list
    #[test]
    fn a_parameter_list_with_a_comma_after_it_is_not_parenthesized() {
        let declaration = "class A[**P]: ...\n";
        let reversed = "class A[P: (...)]\n";
        for written in ["A[[int],]", "A[\n    [int, str],\n]"] {
            check(
                &format!("{declaration}x: {written}\n"),
                &format!("{reversed}x: {written}\n"),
            );
        }
        check(
            &format!("{declaration}x: A[...,]\n"),
            &format!("{reversed}x: A[dynamic,]\n"),
        );
        check(
            &format!("{declaration}def f[**Q](a: A[Q,]): ...\n"),
            &format!("{reversed}def f[Q: (...)](a: A[Q,]): ...\n"),
        );
        check(
            &format!("{declaration}x: A[int,]\n"),
            &format!("{reversed}x: A[(int,)]\n"),
        );
    }

    #[test]
    fn a_bare_parameter_list_inside_another_is_parenthesized() {
        let declaration = "class A[**P]: ...\nclass M[T]: ...\nclass C[**P, R]: ...\n";
        let reversed = "class A[P: (...)]\nclass M[T]\nclass C[P: (...), R]\n";
        for (written, expected) in [
            ("A[A[int]]", "A[(A[(int,)],)]"),
            ("A[A[A[int]]]", "A[(A[(A[(int,)],)],)]"),
            ("A[A[int], A[A[str]]]", "A[(A[(int,)], A[(A[(str,)],)])]"),
            ("A[M[A[int]]]", "A[(M[A[(int,)]],)]"),
            ("A[(A[int] | str)]", "A[((A[(int,)] | str),)]"),
            ("A[C[[int], A[int]]]", "A[(C[[int], A[(int,)]],)]"),
        ] {
            check(
                &format!("{declaration}x: {written}\ny: {written}\n"),
                &format!("{reversed}x: {expected}\ny: {expected}\n"),
            );
        }
    }

    #[test]
    fn a_param_spec_beside_another_type_parameter_is_given_a_list() {
        check(
            "class C[**P, R]: ...\nx: C[[int, str], str]\n",
            "class C[P: (...), R]\nx: C[[int, str], str]\n",
        );
    }

    #[test]
    fn scalar_slice_unchanged() {
        check("a: list[int]\n", "a: list[int]\n");
    }

    #[test]
    fn value_subscript_unchanged() {
        // Value subscripts are never rewritten in either direction: the
        // forward 1-tuple-of-tuple wrap was shelved, so a literal
        // `d[(a, b),]` in `.py` source is faithfully preserved.
        check("d = {}\nv = d[(a, b),]\n", "d = {}\nv = d[(a, b),]\n");
    }

    #[test]
    fn empty_tuple_subscript_unchanged() {
        // `tuple[()]` is the empty tuple type; stripping parens would produce
        // invalid syntax `tuple[]`, so the transform must leave it alone.
        check("a: tuple[()]\n", "a: tuple[()]\n");
    }

    #[test]
    fn nested_inside_optional() {
        check("a: dict[(int, str)] | None\n", "a: dict[int, str]?\n");
    }

    #[test]
    fn recursive_tuple_growth_terminates() {
        // asking for a type mid-walk enters inference at the scope this
        // expression is in, so a recursive body's fixed point is reached from a
        // different query than a whole-file check reaches it from. a body that
        // concatenates onto its own result has to settle either way
        let source = "def shape(tensor):\n    if not hasattr(tensor, '__iter__'):\n        return ()\n    seq = list(tensor)\n    return (len(seq),) + shape(seq[0])\n";
        check(source, source);
    }

    #[test]
    fn call_narrowing_its_own_callee_terminates() {
        // every statement-level call in a basedpython file records an assertion-guard
        // predicate over its arguments, so working out what one of these calls narrows can
        // need a type whose inference reads a place that same call narrows — a question
        // asked while it is already being answered. the subscript is the entry point: it is
        // what asks for a type mid-walk
        let source = "def merge(word):\n    while True:\n        smallest = min(pairs)\n        merged = []\n        while index:\n            merged.extend(word)\n            merged.append(word[index])\n            pairs = pairs_of(word)\n";
        check(source, source);
    }
}
