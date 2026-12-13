use rustc_hash::FxHashSet;
use std::collections::HashSet;

use ruff_macros::{ViolationMetadata, derive_message_formats};
use ruff_python_ast::comparable::ComparableExpr;
use ruff_python_ast::{
    self as ast, AtomicNodeIndex, Expr, ExprBinOp, ExprNoneLiteral, Operator, PythonVersion,
};
use ruff_python_semantic::analyze::typing::{traverse_union, traverse_union_and_optional_where};
use ruff_python_semantic::{BindingKind, Scope, SemanticModel, Symbol};
use ruff_text_size::{Ranged, TextRange, TextSize};

use super::generate_union_fix;
use crate::checkers::ast::Checker;
use crate::codes::Category;
use crate::{Applicability, Edit, Fix, FixAvailability, Violation};

/// ## What it does
/// Checks for duplicate union members.
///
/// ## Why is this bad?
/// Duplicate union members are redundant and should be removed.
///
/// ## Example
/// ```python
/// foo: str | str
/// ```
///
/// Use instead:
/// ```python
/// foo: str
/// ```
///
/// ## Fix safety
/// This rule's fix is marked as safe unless the union contains comments.
///
/// For nested union, the fix will flatten type expressions into a single
/// top-level union.
///
/// ## References
/// - [Python documentation: `typing.Union`](https://docs.python.org/3/library/typing.html#typing.Union)
#[derive(ViolationMetadata)]
#[violation_metadata(stable_since = "v0.0.262", category = Category::Correctness)]
pub(crate) struct DuplicateUnionMember {
    duplicate_name: String,
}

impl Violation for DuplicateUnionMember {
    const FIX_AVAILABILITY: FixAvailability = FixAvailability::Sometimes;

    #[derive_message_formats]
    fn message(&self) -> String {
        format!("Duplicate union member `{}`", self.duplicate_name)
    }

    fn fix_title(&self) -> Option<String> {
        Some(format!(
            "Remove duplicate union member `{}`",
            self.duplicate_name
        ))
    }
}

/// PYI016
pub(crate) fn duplicate_union_member(checker: &Checker, expr: &Expr) {
    let semantic = checker.semantic();

    // basedpython: the `?` that wraps an `x?` checks it, peeling it as below
    if expr.as_optional_type_operand().is_some()
        && semantic
            .current_expression_parent()
            .is_some_and(|parent| parent.as_optional_type_operand().is_some())
    {
        return;
    }

    // basedpython: a wrapped optional is not a union, but what it wraps is still checked
    let mut root = expr;
    let mut peeled = false;
    while let Some(operand) = root.as_optional_type_operand()
        && !is_union_optional(root, semantic)
    {
        root = operand;
        peeled = true;
    }

    if let Some(operand) = root.as_optional_type_operand() {
        // a union around the `x?` checks it with the rest of its members
        if !peeled && (semantic.in_nested_union() || semantic.inside_optional()) {
            return;
        }
        check_union(checker, operand, Some(root), peeled);
    } else {
        check_union(checker, root, None, peeled);
    }
}

/// check the union `union` for duplicate members
///
/// `optional` is the basedpython `x?` whose operand `union` is: its `None` is a member of the
/// union, and the fix keeps it, editing only the operand. `in_optional` is whether the union is
/// the operand of a wrapped optional
fn check_union<'a>(
    checker: &Checker,
    union: &'a Expr,
    optional: Option<&'a Expr>,
    in_optional: bool,
) {
    let semantic = checker.semantic();

    let mut members = Vec::new();
    // basedpython: an `x?` that may be over a type variable may be a wrapped type rather than
    // `x | None`, so it is one opaque member
    traverse_union_and_optional_where(
        &mut |member, parent| members.push((member, parent)),
        semantic,
        union,
        is_union_optional,
    );
    if let Some(optional) = optional
        && members.is_empty()
    {
        // Ex) `None?`, whose operand is its one member
        members.push((union, optional));
    }

    let mut seen_nodes: HashSet<ComparableExpr<'_>, _> = FxHashSet::default();
    let mut unique_nodes: Vec<&Expr> = Vec::new();
    let mut diagnostics = Vec::new();

    let mut union_type = UnionKind::TypingUnion;
    let mut optional_present = false;
    if optional.is_some() {
        optional_present = true;
        seen_nodes.insert((&VIRTUAL_NONE_LITERAL).into());
    }
    for (expr, parent) in members {
        // basedpython's `x?` spells its union with an operator, as `x | None` does
        if matches!(parent, Expr::BinOp(_)) || parent.as_union_optional_operand().is_some() {
            union_type = UnionKind::PEP604;
        }

        let virtual_expr = if is_optional_type(checker, expr, parent) {
            // If the union member stands in for the `None` of an `Optional`, add a virtual `None`
            // literal.
            optional_present = true;
            &VIRTUAL_NONE_LITERAL
        } else {
            expr
        };

        // If we've already seen this union member, raise a violation.
        if seen_nodes.insert(virtual_expr.into()) {
            unique_nodes.push(virtual_expr);
        } else {
            diagnostics.push(checker.report_diagnostic(
                DuplicateUnionMember {
                    duplicate_name: checker.generator().expr(virtual_expr),
                },
                // Use the real expression's range for diagnostics.
                expr.range(),
            ));
        }
    }

    if diagnostics.is_empty() {
        return;
    }

    // Do not reduce `Union[None, ... None]` to avoid introducing a `TypeError` unintentionally
    // e.g. `isinstance(None, Union[None, None])`, if reduced to `isinstance(None, None)`, causes
    // `TypeError: isinstance() arg 2 must be a type, a tuple of types, or a union` to throw.
    if unique_nodes.iter().all(|expr| expr.is_none_literal_expr()) && !optional_present {
        return;
    }

    let fix = match (optional, unique_nodes.as_slice()) {
        // basedpython: an `x?` over `None` alone is `None`. a glued `??` gives the inner `?` the
        // range of the outer one, so there is no fix under a wrapping optional
        (Some(optional), []) => (!in_optional).then(|| {
            fix_replacing(
                checker,
                optional,
                checker.generator().expr(&VIRTUAL_NONE_LITERAL),
            )
        }),
        // basedpython: an `x?` left over an `x?` alone would wrap it, as `x??`
        (
            Some(_),
            [
                Expr::UnaryOp(ast::ExprUnaryOp {
                    op: ast::UnaryOp::Optional,
                    ..
                }),
            ],
        ) => None,
        // basedpython: an `x?` is the union only while its operand is known not to be a type
        // variable, which a `None` the fix removes may have been what made it. Ex) `(T | None)?`,
        // which the fix would leave as the wrapped `(T)?`
        (Some(_), nodes)
            if !nodes
                .iter()
                .any(|node| is_known_non_type_variable(node, semantic)) =>
        {
            None
        }
        // Generate a [`Fix`] for a single type expression, e.g. `int`.
        (_, &[edit_expr]) => Some(fix_replacing(
            checker,
            union,
            checker.generator().expr(edit_expr),
        )),
        // Generate the flattened fix once.
        _ => match union_type {
            // See redundant numeric union
            UnionKind::PEP604 => Some(generate_pep604_fix(
                checker,
                unique_nodes,
                union,
                applicability(checker, union),
            )),
            UnionKind::TypingUnion => {
                // Request `typing.Union`
                let Some(importer) = checker.typing_importer("Union", PythonVersion::lowest())
                else {
                    return;
                };
                generate_union_fix(
                    checker.generator(),
                    &importer,
                    unique_nodes,
                    union,
                    applicability(checker, union),
                )
                .ok()
            }
        },
    };

    if let Some(fix) = fix {
        for diagnostic in &mut diagnostics {
            diagnostic.set_fix(fix.clone());
        }
    }
}

/// a [`Fix`] that replaces `expr` with `content`
fn fix_replacing(checker: &Checker, expr: &Expr, content: String) -> Fix {
    Fix::applicable_edit(
        Edit::range_replacement(content, expr.range()),
        applicability(checker, expr),
    )
}

/// Mark [`Fix`] as unsafe when comments are in range.
fn applicability(checker: &Checker, expr: &Expr) -> Applicability {
    if checker.comment_ranges().intersects(expr.range()) {
        Applicability::Unsafe
    } else {
        Applicability::Safe
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UnionKind {
    /// E.g., `typing.Union[int, str]`
    TypingUnion,
    /// E.g., `int | str`
    PEP604,
}

/// Generate a [`Fix`] for two or more type expressions, e.g. `int | float | complex`.
fn generate_pep604_fix(
    checker: &Checker,
    nodes: Vec<&Expr>,
    annotation: &Expr,
    applicability: Applicability,
) -> Fix {
    debug_assert!(nodes.len() >= 2, "At least two nodes required");

    let new_expr = nodes
        .into_iter()
        .fold(None, |acc: Option<Expr>, right: &Expr| {
            if let Some(left) = acc {
                Some(Expr::BinOp(ExprBinOp {
                    left: Box::new(left),
                    op: Operator::BitOr,
                    right: Box::new(right.clone()),
                    range: TextRange::default(),
                    node_index: ruff_python_ast::AtomicNodeIndex::NONE,
                }))
            } else {
                Some(right.clone())
            }
        })
        .unwrap();

    Fix::applicable_edit(
        Edit::range_replacement(checker.generator().expr(&new_expr), annotation.range()),
        applicability,
    )
}

static VIRTUAL_NONE_LITERAL: Expr = Expr::NoneLiteral(ExprNoneLiteral {
    node_index: AtomicNodeIndex::NONE,
    range: TextRange::new(TextSize::new(0), TextSize::new(0)),
});

/// whether `expr`, a member the union traversal passes with `parent`, stands in for the `None` of an
/// `Optional[x]` or an `x?`, which is its own parent
fn is_optional_type(checker: &Checker, expr: &Expr, parent: &Expr) -> bool {
    checker.semantic().match_typing_expr(expr, "Optional")
        || (std::ptr::eq(expr, parent) && expr.as_union_optional_operand().is_some())
}

/// whether `expr` is an `x?` known to be the union `x | None`, rather than a wrapped type, which
/// it is over another optional or a type variable
fn is_union_optional(expr: &Expr, semantic: &SemanticModel) -> bool {
    expr.as_union_optional_operand()
        .is_some_and(|operand| is_known_non_type_variable(operand, semantic))
}

/// whether the type `expr` denotes is known not to be a bare type variable
///
/// a name is known only where it names a builtin or a class that no other binding could replace
/// (see [`names_class`]), and a union only where one of its members is known, as a union of type
/// variables and `Never` may be a bare type variable. a typing name that a basedpython file uses
/// without importing it, such as a bare `Self` or `Optional[...]`, is not known, as the linter does
/// not resolve it
fn is_known_non_type_variable(expr: &Expr, semantic: &SemanticModel) -> bool {
    // `Self` stands for the enclosing class, which is never itself optional
    if semantic.match_typing_expr(expr, "Self") {
        return true;
    }
    match expr {
        Expr::NoneLiteral(_)
        | Expr::StringLiteral(_)
        | Expr::BytesLiteral(_)
        | Expr::NumberLiteral(_)
        | Expr::BooleanLiteral(_) => true,
        Expr::Name(name) => names_class(name, semantic),
        // Ex) `T?`, which includes `None` or wraps a type, and `T ? E`, a result type
        Expr::UnaryOp(ast::ExprUnaryOp {
            op: ast::UnaryOp::Optional,
            ..
        })
        | Expr::BinOp(ExprBinOp {
            op: Operator::Result,
            ..
        }) => true,
        Expr::BinOp(ExprBinOp {
            op: Operator::BitOr,
            ..
        }) => is_known_non_type_variable_union(expr, semantic),
        Expr::Subscript(ast::ExprSubscript { value, slice, .. }) => {
            if semantic.match_typing_expr(value, "Union") {
                is_known_non_type_variable_union(expr, semantic)
            } else if semantic.match_typing_expr(value, "Annotated") {
                match slice.as_ref() {
                    Expr::Tuple(tuple) => tuple
                        .elts
                        .first()
                        .is_some_and(|first| is_known_non_type_variable(first, semantic)),
                    slice => is_known_non_type_variable(slice, semantic),
                }
            } else {
                // Ex) `Optional[T]`, `Literal[1]` and `list[T]`
                semantic.match_typing_expr(value, "Optional")
                    || semantic.match_typing_expr(value, "Literal")
                    || value
                        .as_name_expr()
                        .is_some_and(|name| names_class(name, semantic))
            }
        }
        _ => false,
    }
}

/// whether one of the members of the union `expr` is known not to be a bare type variable
fn is_known_non_type_variable_union(expr: &Expr, semantic: &SemanticModel) -> bool {
    let mut known = false;
    traverse_union(
        &mut |member, _| known = known || is_known_non_type_variable(member, semantic),
        semantic,
        expr,
    );
    known
}

/// whether `name` names a builtin or a class, which no other binding of the name could make a type
/// variable
///
/// the rule runs once every binding of the module is known, and the type checker reads a
/// basedpython annotation against them all, so a binding after the annotation counts too. so does
/// a binding in every scope the name could be read from, whether or not the linter's own lookup
/// would reach it, as the linter and the type checker read an annotation in a class body
/// differently
fn names_class(name: &ast::ExprName, semantic: &SemanticModel) -> bool {
    if semantic.current_scopes().any(Scope::uses_star_imports) {
        return false;
    }
    // a `global` or `nonlocal` statement binds the name in a scope that is not on its lookup path
    if semantic.scopes.iter().any(|scope| {
        scope.get(&name.id).is_some_and(|id| {
            let binding = semantic.binding(id);
            binding.is_global() || binding.is_nonlocal()
        })
    }) {
        return false;
    }
    let mut bindings = semantic
        .current_scopes()
        .filter_map(|scope| Some((scope, scope.get(&name.id)?)))
        .filter(|(_, id)| !semantic.binding(*id).kind.is_builtin());
    match (bindings.next(), bindings.next()) {
        // a name that nothing in the module binds is a builtin, if it is one at all
        (None, _) => !matches!(semantic.lookup_symbol(&name.id), Symbol::Unbound),
        (Some((scope, id)), None) => {
            matches!(semantic.binding(id).kind, BindingKind::ClassDefinition(_))
                && scope.shadowed_binding(id).is_none()
        }
        (Some(_), Some(_)) => false,
    }
}
