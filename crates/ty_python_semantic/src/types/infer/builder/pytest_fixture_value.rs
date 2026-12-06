use ruff_db::diagnostic::{Annotation, Span};
use ruff_db::parsed::parsed_module;
use ruff_python_ast as ast;
use ruff_text_size::Ranged;

use crate::types::context::LintDiagnosticGuardBuilder;
use crate::types::dedicated::pytest;
use crate::types::dedicated::role::{FunctionFrameworkRole, function_framework_role};
use crate::types::diagnostic::{DIRECT_FIXTURE_CALL, UNKNOWN_FIXTURE};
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

    /// basedpython: reports a call of a name that certainly holds a pytest fixture, where it
    /// certainly fails the test that makes it (see [`pytest::direct_fixture_call`])
    pub(super) fn check_direct_fixture_call(&self, call_expression: &ast::ExprCall) {
        let db = self.db();
        if !self.context.should_check_file() {
            return;
        }
        let ast::Expr::Name(callee) = &*call_expression.func else {
            return;
        };
        let Some(call) =
            pytest::direct_fixture_call(db, self.scope(), callee, call_expression.range())
        else {
            return;
        };
        let Some(builder) = self
            .context
            .report_lint(&DIRECT_FIXTURE_CALL, call_expression)
        else {
            return;
        };
        let mut diagnostic = match &call.name {
            Some(name) if *name != callee.id => builder.into_diagnostic(format_args!(
                "Fixture `{name}` is called directly, through `{}`",
                callee.id
            )),
            _ => {
                builder.into_diagnostic(format_args!("Fixture `{}` is called directly", callee.id))
            }
        };
        let fixture_module =
            parsed_module(db, call.fixture.program_file(db).python_file(db)).load(db);
        let declared = call.name.as_ref().unwrap_or(&callee.id);
        diagnostic.annotate(
            Annotation::secondary(Span::from(call.fixture.focus_range(db, &fixture_module)))
                .message(format_args!("`{declared}` is declared a fixture here")),
        );
        diagnostic.info(
            "pytest fails the test whenever a fixture is called; \
             a test or fixture gets its value by requesting it as a parameter",
        );
    }
}
