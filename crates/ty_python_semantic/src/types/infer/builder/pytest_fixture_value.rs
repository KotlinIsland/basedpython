use ruff_python_ast as ast;

use crate::types::context::LintDiagnosticGuardBuilder;
use crate::types::dedicated::pytest;
use crate::types::dedicated::role::{FunctionFrameworkRole, function_framework_role};
use crate::types::diagnostic::UNKNOWN_FIXTURE;
use crate::types::infer::builder::TypeInferenceBuilder;
use crate::types::{FunctionType, Type};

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

    /// basedpython: reports `request.param` read off the `request` of `function`, a test or a
    /// fixture pytest never passes a parameter (see [`pytest::missing_request_param`])
    pub(super) fn report_missing_request_param(
        &self,
        builder: LintDiagnosticGuardBuilder<'_, '_>,
        function: FunctionType<'db>,
    ) {
        let db = self.db();
        let name = function.name(db);
        if function_framework_role(db, function) == Some(FunctionFrameworkRole::PytestFixture) {
            let mut diagnostic = builder.into_diagnostic(format_args!(
                "`request.param` is read, but pytest passes fixture `{name}` no parameter"
            ));
            diagnostic.info(
                "it declares no `params`, and no `parametrize` mark passes it one with `indirect`",
            );
            diagnostic.info(
                "pytest fails every test that uses it with \
                 `AttributeError: 'SubRequest' object has no attribute 'param'`",
            );
        } else {
            let mut diagnostic = builder.into_diagnostic(format_args!(
                "`request.param` is read, but pytest passes test `{name}` no parameter"
            ));
            diagnostic.info(
                "pytest passes parameters only to fixtures, and fails the test with \
                 `AttributeError: 'TopRequest' object has no attribute 'param'`",
            );
        }
    }
}
