//! pytest's markers where a mark names one: after `pytest.mark.` the markers a run of the module
//! registers complete with what their registrations say of them, and `slow` in `pytest.mark.slow`
//! shows what registers it and goes to the line that does

use ruff_python_ast as ast;
use ty_python_semantic::{
    HasType, PytestMarker, SemanticModel, is_pytest_mark_generator, pytest_markers,
};

use crate::goto::GotoTarget;

/// the registrations of the marker the mark `target` names, where it names one: an attribute of
/// `pytest.mark`. `MarkGenerator` declares those of pytest's own markers for the checker alone,
/// which at runtime are marks as any other is. empty for a name no registration that is read
/// gives
pub(crate) fn named_marker_registrations(
    model: &SemanticModel<'_>,
    target: &GotoTarget<'_>,
) -> Option<Vec<PytestMarker>> {
    let (GotoTarget::Expression(ast::ExprRef::Attribute(attribute))
    | GotoTarget::Call {
        callable: ast::ExprRef::Attribute(attribute),
        ..
    }) = target
    else {
        return None;
    };
    let name = attribute.attr.as_str();
    let generator = attribute.value.inferred_type(model)?;
    if name.starts_with('_')
        || !is_pytest_mark_generator(model.db(), &model.program_environment(), generator)
    {
        return None;
    }
    Some(
        pytest_markers(model.db(), model.program_file())
            .into_iter()
            .filter(|marker| marker.name == name)
            .collect(),
    )
}

/// the markers to offer after `expression.`, where `expression` is `pytest.mark`, each once
pub(crate) fn offered_markers(
    model: &SemanticModel<'_>,
    expression: &ast::Expr,
) -> Option<Vec<PytestMarker>> {
    let generator = expression.inferred_type(model)?;
    if !is_pytest_mark_generator(model.db(), &model.program_environment(), generator) {
        return None;
    }
    let mut offered: Vec<PytestMarker> = Vec::new();
    for marker in pytest_markers(model.db(), model.program_file()) {
        // a name that is no identifier cannot be written after the dot, and one that starts with
        // `_` is refused
        if marker.name.starts_with('_')
            || !ruff_python_stdlib::identifiers::is_identifier(&marker.name)
            || offered.iter().any(|seen| seen.name == marker.name)
        {
            continue;
        }
        offered.push(marker);
    }
    Some(offered)
}

/// a pytest 9.2 whose `skipping` plugin registers `skip`, with a configuration that registers
/// `slow` and a `conftest.py` that registers `network`, under strict markers
#[cfg(test)]
pub(crate) fn marker_test_builder() -> crate::tests::SitePackagesCursorTestBuilder {
    marker_test_builder_declaring("")
}

/// [`marker_test_builder`], with a `MarkGenerator` that declares `declared`, a class body's lines
#[cfg(test)]
pub(crate) fn marker_test_builder_declaring(
    declared: &str,
) -> crate::tests::SitePackagesCursorTestBuilder {
    let mut builder = crate::tests::CursorTest::builder().with_site_packages();
    builder
        .site_packages("_pytest/__init__.py", "")
        .site_packages(
            "_pytest/_version.py",
            "__version_tuple__ = version_tuple = (9, 2, 0)\n",
        )
        .site_packages(
            "_pytest/config/__init__.py",
            r#"
            default_plugins = ("skipping",)
            builtin_plugins = {*default_plugins}

            class Config:
                def addinivalue_line(self, name: str, line: str) -> None: ...
            "#,
        )
        .site_packages(
            "_pytest/skipping.py",
            r#"
            from _pytest.config import Config

            def pytest_configure(config: Config) -> None:
                config.addinivalue_line("markers", "skip(reason=None): skip the test")
            "#,
        )
        .site_packages("_pytest/mark/__init__.pyi", "")
        .site_packages(
            "_pytest/mark/structures.pyi",
            r#"
            from typing import Any

            class MarkDecorator:
                def __call__(self, *args: Any, **kwargs: Any) -> Any: ...

            class MarkGenerator:
                def __getattr__(self, name: str) -> MarkDecorator: ...
            "#
            .replace("def __getattr__", &format!("{declared}def __getattr__")),
        )
        .site_packages(
            "pytest/__init__.pyi",
            r#"
            from _pytest.mark.structures import MarkGenerator

            mark: MarkGenerator
            "#,
        )
        .source(
            "pytest.ini",
            "[pytest]\nstrict_markers = true\nmarkers =\n    slow: tests that take long\n",
        )
        .source(
            "conftest.py",
            r#"
            def pytest_configure(config):
                config.addinivalue_line("markers", "network(host): tests that reach the network")
            "#,
        );
    builder
}
