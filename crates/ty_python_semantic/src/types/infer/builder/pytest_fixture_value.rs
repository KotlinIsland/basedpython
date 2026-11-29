use ruff_python_ast as ast;

use crate::types::Type;
use crate::types::dedicated::pytest;
use crate::types::diagnostic::UNKNOWN_FIXTURE;
use crate::types::infer::builder::TypeInferenceBuilder;

impl<'db> TypeInferenceBuilder<'db, '_> {
    /// basedpython: pytest's `request.getfixturevalue("name")` returns what the fixture pytest
    /// finds for the name provides, which `FixtureRequest` declares as `Any`, and fails where it
    /// finds none (see [`pytest::fixture_value_request`])
    pub(super) fn pytest_fixture_value(
        &self,
        call_expression: &ast::ExprCall,
        callable_type: Type<'db>,
    ) -> Option<Type<'db>> {
        let db = self.db();
        let request = pytest::fixture_value_request(
            db,
            self.program_environment(),
            self.scope(),
            call_expression,
            callable_type,
        )?;
        if let Some(unknown) = request.unknown
            && let Some(builder) = self.context.report_lint(&UNKNOWN_FIXTURE, request.range)
        {
            pytest::report_unknown_fixture(db, builder, &request.name, unknown);
        }
        request.ty
    }
}
