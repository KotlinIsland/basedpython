use crate::checkers::ast::Checker;
use crate::rules::flake8_pyi;

/// Run lint rules over all deferred type unions in the [`SemanticModel`].
///
/// [`SemanticModel`]: ruff_python_semantic::SemanticModel
pub(crate) fn deferred_union_types(checker: &mut Checker) {
    let union_types = std::mem::take(checker.analyze.union_types.get_mut());
    for snapshot in union_types {
        checker.semantic.restore(snapshot);

        let checker = &*checker;

        if let Some(expr) = checker.semantic.current_expression() {
            flake8_pyi::rules::duplicate_union_member(checker, expr);
        }
    }
}
