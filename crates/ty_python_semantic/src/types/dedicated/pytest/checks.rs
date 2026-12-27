//! what pytest refuses of the tests, fixtures and calls of a file, which is only ever reported
//!
//! these checks ask where the project collects a test and which fixtures every node it is
//! collected under sees, so they run once the file is inferred rather than while a body is: the
//! inference of a body that asked them would join every test module of the project into one cycle
//! with the declarations that read the body. each is reported in the scope it is about, so
//! `@no_type_check` and code ty takes for unreachable suppress it as they do in inference. a call
//! or a `request.param` read is reported only in the body of a test or a fixture, never in the
//! decorators or the defaults of a function, which `@no_type_check` covers in inference without
//! being an enclosing scope of them

use ruff_db::diagnostic::{Annotation, Span};
use ruff_db::parsed::{ParsedModuleRef, parsed_module};
use ruff_python_ast::name::Name;
use ruff_python_ast::visitor::source_order::{self, SourceOrderVisitor, TraversalSignal};
use ruff_python_ast::{self as ast, AnyNodeRef, ExprRef};
use ruff_text_size::{Ranged, TextRange};
use rustc_hash::FxHashSet;
use ty_python_core::ProgramFile;
use ty_python_core::scope::{FileScopeId, NodeWithScopeRef};
use ty_python_core::{global_scope, place_table, semantic_index};

use ty_python_core::definition::{Definition, DefinitionKind};

use super::fixture_values::{fixture_value_request, home_fixture_value_request};
use super::nodes::CollectionNode;
use super::values::{self, PassedValue};
use super::verification::{self, SiteFixture, SiteValue};
use super::{
    FIXTURE_STACK_RED_ZONE, FIXTURE_STACK_SIZE, FixtureLookup, FixtureResolution,
    ParametrizedValue, ResolvedFixture, UnknownFixture, direct_fixture_call, fixture_value_type,
    home_lookup, injected_parameter_type, is_fixture_request, is_own_name, missing_request_param,
    missing_under, node_id, parametrized_values, parametrized_values_at_home, passed_request,
    report_unknown_fixture, request_param_site, requested_fixture_names, requests_may_be_recursive,
    resolution_of, resolve_fixture, scope_mismatch, test_marks_may_be_unread,
};
use super::{RoleReading, collected_role};
use super::{Unread, UnreadScope, fixtures, plugins, relative_path};
use crate::types::constraints::ConstructionBudget;
use crate::types::context::InferContext;
use crate::types::dedicated::role::{FunctionFrameworkRole, function_framework_role};
use crate::types::diagnostic::{
    ABSTRACT_METHOD_CALL, DIRECT_FIXTURE_CALL, FIXTURE_SCOPE_MISMATCH, INCONSISTENT_FIXTURE_TYPE,
    INVALID_FIXTURE_TYPE, MISSING_REQUEST_PARAM, TypeCheckDiagnostics, UNKNOWN_FIXTURE,
    UNTYPED_FIXTURE_REQUEST, UNVERIFIABLE_FIXTURE_TYPE,
};
use crate::types::infer::{
    infer_complete_scope_types, infer_definition_types, original_class_type,
};
use crate::types::optional_chain::optional_chain_present;
use crate::types::signatures::Parameter;
use crate::types::typevar::TypeVarSet;
use crate::types::{FunctionType, ProgramEnvironment, Type, UnionType, binding_type};
use crate::{Db, FxIndexMap};

/// reports what pytest refuses of each test and fixture of `file`, of each call of a fixture, of
/// each `request.getfixturevalue` call and of each `request.param` read
pub(in crate::types) fn report_function_checks(
    db: &dyn Db,
    file: ProgramFile<'_>,
    diagnostics: &mut TypeCheckDiagnostics,
) {
    if !db.should_check_file(file.file(db)) {
        return;
    }
    let parsed = parsed_module(db, file.python_file(db)).load(db);
    let mut nodes = Nodes::default();
    source_order::walk_body(&mut nodes, parsed.suite());
    if nodes.is_empty() {
        return;
    }
    let env = ProgramEnvironment::from_file(file);
    let mut checks = Checks {
        db,
        env: &env,
        file,
        parsed: &parsed,
        contexts: FxIndexMap::default(),
        request_params_checked: FxHashSet::default(),
        fixture_values_checked: FxHashSet::default(),
    };
    for function in nodes.functions {
        checks.check_function(function);
    }
    for call in nodes.calls {
        checks.check_call(call);
    }
    for attribute in nodes.attributes {
        checks.check_request_param(attribute);
    }
    for (_, context) in checks.contexts {
        diagnostics.extend(&context.finish().diagnostics);
    }
}

/// the functions, calls and loaded attributes of a module, in any scope
#[derive(Default)]
struct Nodes<'ast> {
    functions: Vec<&'ast ast::StmtFunctionDef>,
    calls: Vec<&'ast ast::ExprCall>,
    attributes: Vec<&'ast ast::ExprAttribute>,
}

impl Nodes<'_> {
    fn is_empty(&self) -> bool {
        self.functions.is_empty() && self.calls.is_empty() && self.attributes.is_empty()
    }
}

impl<'ast> SourceOrderVisitor<'ast> for Nodes<'ast> {
    fn enter_node(&mut self, node: AnyNodeRef<'ast>) -> TraversalSignal {
        match node {
            AnyNodeRef::StmtFunctionDef(function) => self.functions.push(function),
            AnyNodeRef::ExprCall(call) => self.calls.push(call),
            AnyNodeRef::ExprAttribute(attribute) if attribute.ctx.is_load() => {
                self.attributes.push(attribute);
            }
            // `request.param += 1` reads the attribute before it writes it
            AnyNodeRef::StmtAugAssign(assign) => {
                if let ast::Expr::Attribute(attribute) = &*assign.target {
                    self.attributes.push(attribute);
                }
            }
            _ => {}
        }
        TraversalSignal::Traverse
    }
}

struct Checks<'db, 'a> {
    db: &'db dyn Db,
    env: &'a ProgramEnvironment<'db>,
    file: ProgramFile<'db>,
    parsed: &'a ParsedModuleRef,
    /// the context of each scope a diagnostic is reported in
    contexts: FxIndexMap<FileScopeId, InferContext<'db, 'a>>,
    /// the fixtures whose `request.param` was checked at the items that set them up, at the
    /// first read of it
    request_params_checked: FxHashSet<FunctionType<'db>>,
    /// the functions and names whose `getfixturevalue` was checked at the items that run the
    /// function, at the first call of it
    fixture_values_checked: FxHashSet<(FunctionType<'db>, Name)>,
}

impl<'db, 'a> Checks<'db, 'a> {
    fn context(&mut self, scope: FileScopeId) -> &InferContext<'db, 'a> {
        self.contexts.entry(scope).or_insert_with(|| {
            InferContext::new(
                self.db,
                self.env,
                scope.to_scope_id(self.db, self.file),
                self.file.file(self.db),
                self.file,
                self.parsed,
            )
        })
    }

    /// checks a pytest test or fixture: its parameters against the fixtures they resolve to. a
    /// function pytest does not manage is left untouched. its `parametrize` marks are checked
    /// with the module, as pytest collects it (see `pytest::report_collection_failures`)
    fn check_function(&mut self, node: &ast::StmtFunctionDef) {
        let db = self.db;
        let index = semantic_index(db, self.file);
        let definition = index.expect_single_definition(db, node);
        let Some(function) = infer_definition_types(db, definition).function_type(definition)
        else {
            return;
        };
        if !collected_role(db, function).is_some_and(FunctionFrameworkRole::is_pytest) {
            return;
        }
        let scope = index.node_scope(NodeWithScopeRef::Function(node));
        if collected_role(db, function) == Some(FunctionFrameworkRole::PytestTest) {
            self.check_abstract_fixtures(definition.file_scope(db), function, node.name.range);
        }
        let callable = function.signature(db);
        let Some(signature) = callable.iter().last() else {
            return;
        };
        let mut marks_unread: Option<bool> = None;
        for parameter in signature.parameters() {
            if parameter.is_variadic() || parameter.is_keyword_variadic() {
                continue;
            }
            let Some(name) = parameter.name() else {
                continue;
            };
            // whether what the function's home gives the parameter is checked: what any other
            // node gives it is checked as each item is (see `check_item_values`)
            let mut home_reached = true;
            if let Some(definition) = parameter.definition()
                && requested_fixture_names(db, function).contains(name)
            {
                let range = definition.focus_range(db, self.parsed).range();
                home_reached =
                    self.check_item_values(scope, function, parameter, definition, name, range);
            }
            // a name a `parametrize` mark passes directly is no fixture's. what the home passes is
            // checked wherever it is read, though another node's marks may not be: those nodes are
            // checked as their items are
            let home_values = parametrized_values_at_home(db, function, name);
            if home_reached && let Some(values) = &home_values {
                self.check_parametrized_values(scope, parameter, name, values);
            }
            if home_values.is_some() || parametrized_values(db, function, name).is_some() {
                continue;
            }
            if !is_fixture_request(db, function, name) {
                continue;
            }
            let Some(range) = parameter
                .definition()
                .map(|definition| definition.focus_range(db, self.parsed).range())
            else {
                continue;
            };

            self.check_fixture_request(scope, function, name, range);

            if let Some((node, class)) = missing_under(db, function, name)
                && !*marks_unread.get_or_insert_with(|| test_marks_may_be_unread(db, function))
                && let Some(builder) = self.context(scope).report_lint(&UNKNOWN_FIXTURE, range)
            {
                report_unknown_fixture(db, builder, name, UnknownFixture::Under(node, class));
            }

            if home_reached {
                let lookup = home_lookup(db, function, name);
                if let FixtureResolution::Resolved(mut fixture) =
                    resolution_of(db, self.env, self.file, lookup)
                {
                    if matches!(lookup, FixtureLookup::Request)
                        && let Some(passed) =
                            passed_request(db, self.env, function, RoleReading::Collected)
                    {
                        fixture.provided_type = Some(passed);
                    }
                    self.check_fixture_annotation(scope, parameter, name, range, &fixture);
                }
            }
            match resolve_fixture(db, self.env, function, name) {
                FixtureResolution::Resolved(_) | FixtureResolution::Undetermined => {}
                FixtureResolution::Missing => {
                    // a fixture asking for its own name with nothing of it to override asks for
                    // itself, which pytest refuses as a recursive dependency rather than a fixture
                    // it does not find (see `pytest::report_fixture_cycles`)
                    if is_own_name(db, function, name) && requests_may_be_recursive(db, function) {
                        continue;
                    }
                    // a mark the checker does not read may pass the name
                    if !*marks_unread.get_or_insert_with(|| test_marks_may_be_unread(db, function))
                        && let Some(builder) =
                            self.context(scope).report_lint(&UNKNOWN_FIXTURE, range)
                    {
                        report_unknown_fixture(db, builder, name, UnknownFixture::Anywhere);
                    }
                }
            }
        }
    }

    /// checks the annotation of `parameter`, which pytest fills from the fixture of `name`
    /// `fixture` the function's home finds, against what the fixture provides. only an explicitly
    /// annotated parameter can disagree with it; an unannotated one adopts its type, whether it
    /// is left gradual or given an anonymous hole
    fn check_fixture_annotation(
        &mut self,
        scope: FileScopeId,
        parameter: &Parameter<'db>,
        name: &Name,
        range: TextRange,
        fixture: &ResolvedFixture<'db>,
    ) {
        let (db, env) = (self.db, self.env);
        if !parameter.should_annotation_be_displayed()
            || parameter.annotated_type().is_inferred_parameter_hole(db)
        {
            return;
        }
        let Some(provided) = fixture.provided_type else {
            return;
        };
        let declared = parameter.annotated_type();
        if provided.is_assignable_to(db, env, declared) {
            return;
        }
        // pytest calls the function with the value, so a type variable of the annotation is solved
        // to one that takes it, where its bound or constraints allow one. a search that gives up
        // has not ruled one out
        let may_be_solved_for = |value: Type<'db>| {
            value
                .when_constraint_set_assignable_to_owned(db, env, declared, TypeVarSet::All)
                .query(|_, when| {
                    !matches!(
                        when.try_has_no_valid_solutions(db, env, &ConstructionBudget::default()),
                        Ok(true)
                    )
                })
        };
        if declared.has_typevar(db, env)
            && match provided {
                // each call passes one value, and is solved for that one
                Type::Union(union) => union.elements(db).iter().copied().all(may_be_solved_for),
                _ => may_be_solved_for(provided),
            }
        {
            return;
        }
        let Some(builder) = self
            .context(scope)
            .report_lint(&INVALID_FIXTURE_TYPE, range)
        else {
            return;
        };
        let mut diagnostic = builder.into_diagnostic(format_args!(
            "Fixture `{name}` provides `{}`, but the parameter is annotated `{}`",
            provided.display(db, env),
            declared.display(db, env),
        ));
        if let Some(fixture_definition) = fixture.definition {
            let fixture_module =
                parsed_module(db, fixture_definition.program_file(db).python_file(db)).load(db);
            let span = Span::from(fixture_definition.focus_range(db, &fixture_module));
            diagnostic.annotate(Annotation::secondary(span).message("fixture defined here"));
        }
    }

    /// checks what pytest passes `parameter`, defined by `definition` at `range`, which pytest
    /// fills by `name`, at each item it runs `function` for, a test or a fixture, against the type
    /// its body was typed with (see [`verification`]). a value the function's home gives it too is
    /// checked as the home is (see `check_fixture_annotation` and `check_parametrized_values`),
    /// and a value of a gradual type is not. where a source the checker cannot read may pass the
    /// parameter, it is reported as `unverifiable-fixture-type` instead, unless its type is gradual
    ///
    /// returns whether the home's value is checked: whether some item passes the parameter what
    /// its home gives it, or no item whose value is read reaches it, so that the home is all that
    /// says what it may be passed. a parameter annotated with what every test that uses a fixture gives it, though its
    /// home gives it something else, is passed nothing it does not admit
    fn check_item_values(
        &mut self,
        scope: FileScopeId,
        function: FunctionType<'db>,
        parameter: &Parameter<'db>,
        definition: Definition<'db>,
        name: &Name,
        range: TextRange,
    ) -> bool {
        let (db, env) = (self.db, self.env);
        let home = injected_parameter_type(db, env, function, name);
        let home_values = values::home_direct_values(db, function.definition(db), name);
        let items: Vec<_> = verification::site_values(db, function, name)
            .into_iter()
            .map(|(node, test, value)| {
                let provided = match &value {
                    // a binding of a dynamic value that may be the fixture passes a value of a
                    // dynamic type, beside what the fixtures behind it provide
                    SiteValue::Fixtures { fixtures, dynamic } => Some(
                        provided_type(db, env, &node, fixtures).map(|provided| match dynamic {
                            Some(_) => {
                                UnionType::from_elements(db, env, [Type::unknown(), provided])
                            }
                            None => provided,
                        }),
                    ),
                    SiteValue::Direct(_) | SiteValue::Undetermined(_) | SiteValue::Missing => None,
                };
                (node, test, value, provided)
            })
            .collect();
        // an item whose value is not read may pass the home's, and one pytest finds no fixture
        // for passes nothing, so only the others decide whether no item reaches the site
        let home_reached = items.iter().all(|(_, _, value, _)| {
            matches!(value, SiteValue::Undetermined(_) | SiteValue::Missing)
        }) || items.iter().any(|(_, _, value, provided)| match value {
            SiteValue::Fixtures { .. } => *provided == Some(home),
            SiteValue::Direct(values) => matches!(
                home_values,
                Some(values::DirectValues::Read(home_values)) if home_values == values
            ),
            SiteValue::Undetermined(_) | SiteValue::Missing => false,
        });
        let typed = binding_type(db, definition);
        let annotated = parameter.should_annotation_be_displayed()
            && !parameter.annotated_type().is_inferred_parameter_hole(db);
        // a body typed with a gradual type, or with a type variable such as an anonymous hole,
        // takes whatever it is passed
        if typed.is_dynamic() || typed.has_typevar(db, env) {
            // a function whose home gives it no role is a test only where pytest collects it
            // elsewhere, which gave the parameter no fixture's type
            if !annotated
                && function_framework_role(db, function).is_none()
                && let Some((node, test, _, _)) = items.first()
            {
                let mut passed = Vec::new();
                let mut known = true;
                for (_, _, value, provided) in &items {
                    match (value, provided) {
                        (SiteValue::Fixtures { .. }, Some(Some(provided))) => {
                            passed.push(*provided);
                        }
                        (SiteValue::Direct(values), _) => {
                            passed.extend(values.iter().map(|value| value.ty));
                        }
                        _ => known = false,
                    }
                }
                let passed = known
                    .then(|| UnionType::from_elements(db, env, passed))
                    .filter(|passed| !passed.is_never() && !passed.is_dynamic());
                self.report_untyped_request(scope, name, range, node, *test, passed);
            }
            return home_reached;
        }
        // a union with a dynamic element admits what a source that is not read passes as much as
        // a gradual type does
        let gradual = match typed {
            Type::Union(union) => union.elements(db).iter().any(Type::is_dynamic),
            _ => false,
        };
        let mut unverified: Vec<Unread<'db>> = Vec::new();
        let mut reported: Vec<Type<'db>> = Vec::new();
        for (node, test, value, provided) in items {
            let (passed, source) = match &value {
                SiteValue::Fixtures { fixtures, dynamic } => {
                    let Some(Some(provided)) = provided else {
                        continue;
                    };
                    if home == Some(provided) {
                        continue;
                    }
                    (
                        provided,
                        Passed::Fixture {
                            fixture: fixtures.first().map(|fixture| fixture.definition),
                            dynamic: *dynamic,
                        },
                    )
                }
                SiteValue::Direct(values) => {
                    if let Some(values::DirectValues::Read(home_values)) = home_values
                        && home_values == values
                    {
                        continue;
                    }
                    let mut passed = Vec::new();
                    let mut first = None;
                    for value in values {
                        // an annotated parameter types each value as the value of an assignment
                        // to the annotation would be, with the annotation as its context
                        let ty = if annotated {
                            value.declared_as(db, typed)
                        } else {
                            value.ty
                        };
                        if ty.is_dynamic() || ty.is_assignable_to(db, env, typed) {
                            continue;
                        }
                        first.get_or_insert(*value);
                        passed.push(ty);
                    }
                    let Some(first) = first else {
                        continue;
                    };
                    (
                        UnionType::from_elements(db, env, passed),
                        Passed::Parametrized(first),
                    )
                }
                SiteValue::Undetermined(unread) => {
                    if !gradual && !unverified.contains(unread) {
                        unverified.push(*unread);
                        let site = Site {
                            function,
                            name,
                            range,
                            typed,
                            kind: SiteKind::Parameter,
                        };
                        self.report_unverifiable(scope, &site, &node, test, *unread);
                    }
                    continue;
                }
                // pytest passes nothing there
                SiteValue::Missing => continue,
            };
            if passed.is_assignable_to(db, env, typed) || reported.contains(&passed) {
                continue;
            }
            reported.push(passed);
            let Some((node_id, binding)) = node_id(db, &node) else {
                continue;
            };
            let Some(builder) = self
                .context(scope)
                .report_lint(&INCONSISTENT_FIXTURE_TYPE, range)
            else {
                continue;
            };
            let test_name = infer_definition_types(db, test)
                .function_type(test)
                .map(|test| test.name(db).clone());
            let test_name = test_name.as_ref().map_or("the test", Name::as_str);
            let item = if test == function.definition(db) {
                format!("`{test_name}` is collected under `{node_id}`")
            } else {
                format!(
                    "Fixture `{}` is set up for `{test_name}` collected under `{node_id}`",
                    function.name(db)
                )
            };
            let mut diagnostic = match source {
                Passed::Fixture { .. } => builder.into_diagnostic(format_args!(
                    "{item}, where `{name}` provides `{}`, but its body was typed with `{}`",
                    passed.display(db, env),
                    typed.display(db, env),
                )),
                Passed::Parametrized(_) => builder.into_diagnostic(format_args!(
                    "{item}, where `parametrize` passes `{name}` `{}`, \
                     but its body was typed with `{}`",
                    passed.display(db, env),
                    typed.display(db, env),
                )),
            };
            match source {
                Passed::Fixture { fixture, dynamic } => {
                    if let Some(fixture) = fixture {
                        let module = parsed_module(db, fixture.python_file(db)).load(db);
                        diagnostic.annotate(
                            Annotation::secondary(Span::from(fixture.focus_range(db, &module)))
                                .message(format_args!("the `{name}` pytest finds there")),
                        );
                    }
                    if let Some(dynamic) = dynamic {
                        let module = parsed_module(db, dynamic.python_file(db)).load(db);
                        diagnostic.annotate(
                            Annotation::secondary(Span::from(dynamic.focus_range(db, &module)))
                                .message(format_args!(
                                    "found first where this holds a fixture `{name}`"
                                )),
                        );
                    }
                }
                Passed::Parametrized(value) => {
                    diagnostic.annotate(
                        Annotation::secondary(
                            Span::from(value.definition.program_file(db).file(db))
                                .with_range(value.range),
                        )
                        .message("value passed here"),
                    );
                }
            }
            if let Some(binding) = binding {
                let module = parsed_module(db, binding.python_file(db)).load(db);
                diagnostic.annotate(
                    Annotation::secondary(Span::from(binding.focus_range(db, &module)))
                        .message("pytest collects the test through this name"),
                );
            }
        }
        home_reached
    }

    /// reports the parameter `name` at `range` of the test `test`, which pytest collects only away
    /// from where it is written, such as under `node`, where it has no annotation, so that its body
    /// takes whatever it is passed. `passed` is the type to annotate it with, where every value
    /// pytest passes it is known
    fn report_untyped_request(
        &mut self,
        scope: FileScopeId,
        name: &Name,
        range: TextRange,
        node: &CollectionNode<'db>,
        test: Definition<'db>,
        passed: Option<Type<'db>>,
    ) {
        let (db, env) = (self.db, self.env);
        let Some(builder) = self
            .context(scope)
            .report_lint(&UNTYPED_FIXTURE_REQUEST, range)
        else {
            return;
        };
        let test_name = infer_definition_types(db, test)
            .function_type(test)
            .map(|test| format!("`{}`", test.name(db)));
        let test_name = test_name.as_deref().unwrap_or("the test");
        let mut diagnostic = builder.into_diagnostic(format_args!(
            "{test_name} is not known to be a test where it is written, so `{name}` is not \
             typed with what pytest passes it"
        ));
        if let Some((node_id, binding)) = node_id(db, node) {
            match binding {
                Some(binding) => {
                    let module = parsed_module(db, binding.python_file(db)).load(db);
                    diagnostic.annotate(
                        Annotation::secondary(Span::from(binding.focus_range(db, &module)))
                            .message(format_args!(
                                "pytest collects the test under `{node_id}` through this name"
                            )),
                    );
                }
                None => diagnostic.info(format_args!("pytest collects the test under `{node_id}`")),
            }
        }
        if let Some(passed) = passed {
            diagnostic.info(format_args!(
                "annotate `{name}` with `{}`, what pytest passes it, to check the body against it",
                passed.display(db, env),
            ));
        } else {
            diagnostic.info(format_args!(
                "annotate `{name}` with a type every value pytest may pass it has, to check the \
                 body against it"
            ));
        }
    }

    /// reports `site`, which pytest passes what `unread` gives where it runs the test `test` under
    /// `node`: a source that cannot be read, so the value cannot be verified. a binding of a
    /// dynamic value is a source that is read, admitted as any value of a gradual type is
    fn report_unverifiable(
        &mut self,
        scope: FileScopeId,
        site: &Site<'db, '_>,
        node: &CollectionNode<'db>,
        test: Definition<'db>,
        unread: Unread<'db>,
    ) {
        let (db, env) = (self.db, self.env);
        let name = site.name;
        // the rule is checked first, as describing the source reads the bindings of its scope
        let Some(builder) = self
            .context(scope)
            .report_lint(&UNVERIFIABLE_FIXTURE_TYPE, site.range)
        else {
            return;
        };
        // a hook calling the test in pytest's place passes `getfixturevalue` its own `request`
        let request = Name::new_static("request");
        let described = match (site.kind, unread) {
            (SiteKind::FixtureValue, Unread::CallHook(_)) => &request,
            _ => name,
        };
        let Some(source) = describe_unread(db, unread, described) else {
            return;
        };
        let Some((node_id, binding)) = node_id(db, node) else {
            return;
        };
        let test_name = infer_definition_types(db, test)
            .function_type(test)
            .map(|test| format!("`{}`", test.name(db)));
        let test_name = test_name.as_deref().unwrap_or("the test");
        let item = if test == site.function.definition(db) {
            format!("{test_name} is collected under `{node_id}`")
        } else {
            format!(
                "Fixture `{}` is set up for {test_name} collected under `{node_id}`",
                site.function.name(db)
            )
        };
        let shown = match site.kind {
            SiteKind::Parameter => name.to_string(),
            SiteKind::RequestParam => "request.param".to_string(),
            SiteKind::FixtureValue => format!("getfixturevalue(\"{name}\")"),
        };
        let mut diagnostic = builder.into_diagnostic(format_args!(
            "{item}, where {}, so `{shown}` cannot be verified against `{}`, \
             the type its body was typed with",
            source.description,
            site.typed.display(db, env),
        ));
        if let Some((file, range)) = source.location {
            diagnostic.annotate(
                Annotation::secondary(Span::from(file.file(db)).with_range(range))
                    .message("not read"),
            );
        }
        if let Some(binding) = binding {
            let module = parsed_module(db, binding.python_file(db)).load(db);
            diagnostic.annotate(
                Annotation::secondary(Span::from(binding.focus_range(db, &module)))
                    .message("pytest collects the test through this name"),
            );
        }
        match site.kind {
            SiteKind::Parameter => diagnostic.info(
                "annotate the parameter with a type every value pytest may pass it has, \
                 or with `Any` where that is not known",
            ),
            SiteKind::RequestParam => diagnostic.info(
                "`request.param` is typed with the `params` declared along the fixture's chain \
                 where it is written",
            ),
            SiteKind::FixtureValue => diagnostic.info(
                "`getfixturevalue` is typed with what the place the function is written in gives \
                 the name",
            ),
        }
    }

    /// reports each item of the test `function`, whose name is at `range`, where pytest calls a
    /// fixture that is an abstract method with a trivial body (see
    /// [`verification::abstract_fixtures`])
    fn check_abstract_fixtures(
        &mut self,
        scope: FileScopeId,
        function: FunctionType<'db>,
        range: TextRange,
    ) {
        let db = self.db;
        let mut reported: Vec<Definition<'db>> = Vec::new();
        for (node, fixture, name) in verification::abstract_fixtures(db, function.definition(db)) {
            if reported.contains(&fixture) {
                continue;
            }
            reported.push(fixture);
            let Some((node_id, binding)) = node_id(db, &node) else {
                continue;
            };
            let Some(builder) = self
                .context(scope)
                .report_lint(&ABSTRACT_METHOD_CALL, range)
            else {
                continue;
            };
            let mut diagnostic = builder.into_diagnostic(format_args!(
                "`{}` is collected under `{node_id}`, where pytest calls the abstract fixture `{name}`",
                function.name(db),
            ));
            let module = parsed_module(db, fixture.python_file(db)).load(db);
            diagnostic.annotate(
                Annotation::secondary(Span::from(fixture.focus_range(db, &module))).message(
                    format_args!("`{name}` is an abstract method with a trivial body"),
                ),
            );
            if let Some(binding) = binding {
                let module = parsed_module(db, binding.python_file(db)).load(db);
                diagnostic.annotate(
                    Annotation::secondary(Span::from(binding.focus_range(db, &module)))
                        .message("pytest collects the test through this name"),
                );
            }
            diagnostic.info(
                "pytest collects a class `inspect.isabstract` doesn't call abstract, and calls \
                 the fixture's function there, whose trivial body returns `None`",
            );
        }
    }

    /// checks what pytest refuses of a fixture's request of `name`, made by the parameter at
    /// `range`, as it sets the fixture up: a fixture of a narrower scope. a request that leads back
    /// to the fixture is checked once the file is inferred (see `pytest::report_fixture_cycles`)
    fn check_fixture_request(
        &mut self,
        scope: FileScopeId,
        function: FunctionType<'db>,
        name: &Name,
        range: TextRange,
    ) {
        let db = self.db;
        let Some(mismatch) = scope_mismatch(db, function, name) else {
            return;
        };
        let Some(builder) = self
            .context(scope)
            .report_lint(&FIXTURE_SCOPE_MISMATCH, range)
        else {
            return;
        };
        let requesting = mismatch.requesting.as_str();
        let function_name = function.name(db);
        let mut diagnostic = match &*mismatch.requested {
            [(_, first), rest @ ..] if rest.iter().all(|(_, scope)| scope == first) => builder
                .into_diagnostic(format_args!(
                    "`{requesting}`-scoped fixture `{function_name}` requests `{name}`, \
                     a `{}`-scoped fixture",
                    first.as_str(),
                )),
            _ => builder.into_diagnostic(format_args!(
                "`{requesting}`-scoped fixture `{function_name}` requests `{name}`, \
                 a fixture of a narrower scope",
            )),
        };
        for (fixture, scope) in &mismatch.requested {
            let fixture_module =
                parsed_module(db, fixture.program_file(db).python_file(db)).load(db);
            diagnostic.annotate(
                Annotation::secondary(Span::from(fixture.focus_range(db, &fixture_module)))
                    .message(format_args!(
                        "`{name}` is defined here with scope `{}`",
                        scope.as_str()
                    )),
            );
        }
        diagnostic.info(
            "pytest fails every test that uses the fixture with a `ScopeMismatch`: \
             a fixture can only request fixtures of its own scope or a wider one",
        );
    }

    /// checks the values `parametrize` marks pass a test's parameter against its annotation,
    /// each value reported where it is written. a value of a gradual type is not checked
    fn check_parametrized_values(
        &mut self,
        scope: FileScopeId,
        parameter: &Parameter<'db>,
        name: &Name,
        values: &[ParametrizedValue<'db>],
    ) {
        let (db, env) = (self.db, self.env);
        // an unannotated parameter takes the values' type
        if !parameter.should_annotation_be_displayed()
            || parameter.annotated_type().is_inferred_parameter_hole(db)
        {
            return;
        }
        let declared = parameter.annotated_type();
        // a type variable of the test is solved by what pytest passes it
        if declared.has_typevar(db, env) {
            return;
        }
        let Some(parameter_range) = parameter
            .definition()
            .map(|definition| definition.focus_range(db, self.parsed).range())
        else {
            return;
        };
        for value in values {
            // each value is checked as the value of an assignment to the annotation would be,
            // with the annotation as its context
            let ty = value.declared_as(db, declared);
            if ty.is_dynamic() || ty.is_assignable_to(db, env, declared) {
                continue;
            }
            // a value written in another module, as a mark a variable there holds is, is
            // reported at the parameter
            let file = value.file(db);
            let in_file = file == self.file;
            let range = if in_file {
                value.range()
            } else {
                parameter_range
            };
            let context = self.context(scope);
            let Some(builder) = context.report_lint(&INVALID_FIXTURE_TYPE, range) else {
                continue;
            };
            let mut diagnostic = builder.into_diagnostic(format_args!(
                "`parametrize` passes `{}` to `{name}`, which is annotated `{}`",
                ty.display(db, env),
                declared.display(db, env),
            ));
            if in_file {
                diagnostic.annotate(
                    Annotation::secondary(context.span(parameter_range))
                        .message("passed to this parameter"),
                );
            } else {
                diagnostic.annotate(
                    Annotation::secondary(Span::from(file.file(db)).with_range(value.range()))
                        .message("value passed here"),
                );
            }
        }
    }

    /// checks a call: of a name that certainly holds a fixture, where it certainly fails the test
    /// that makes it (see [`direct_fixture_call`]), and of `request.getfixturevalue` with a fixture
    /// pytest certainly does not find (see [`fixture_value_request`])
    fn check_call(&mut self, call: &ast::ExprCall) {
        let db = self.db;
        let index = semantic_index(db, self.file);
        let Some(scope) = index.try_expression_scope_id(&ExprRef::Call(call)) else {
            return;
        };
        let scope_id = scope.to_scope_id(db, self.file);
        if let ast::Expr::Name(callee) = &*call.func
            && let Some(fixture_call) = direct_fixture_call(db, scope_id, callee, call.range())
            && let Some(builder) = self.context(scope).report_lint(&DIRECT_FIXTURE_CALL, call)
        {
            let mut diagnostic = match &fixture_call.name {
                Some(name) if *name != callee.id => builder.into_diagnostic(format_args!(
                    "Fixture `{name}` is called directly, through `{}`",
                    callee.id
                )),
                _ => builder
                    .into_diagnostic(format_args!("Fixture `{}` is called directly", callee.id)),
            };
            let fixture_module =
                parsed_module(db, fixture_call.fixture.program_file(db).python_file(db)).load(db);
            let declared = fixture_call.name.as_ref().unwrap_or(&callee.id);
            diagnostic.annotate(
                Annotation::secondary(Span::from(
                    fixture_call.fixture.focus_range(db, &fixture_module),
                ))
                .message(format_args!("`{declared}` is declared a fixture here")),
            );
            diagnostic.info(
                "pytest fails the test whenever a fixture is called; \
                 a test or fixture gets its value by requesting it as a parameter",
            );
        }

        let Some(callee) =
            infer_complete_scope_types(db, scope_id).try_expression_type(&*call.func)
        else {
            return;
        };
        if let Some(request) = fixture_value_request(db, self.env, scope_id, call, callee)
            && let Some(unknown) = request.unknown
            && let Some(builder) = self
                .context(scope)
                .report_lint(&UNKNOWN_FIXTURE, request.range)
        {
            report_unknown_fixture(db, builder, &request.name, unknown);
        }
        if let Some(request) = home_fixture_value_request(db, self.env, scope_id, call, callee) {
            self.check_fixture_value_items(scope, &request);
        }
    }

    /// checks `request.param` read off the `request` of a test or of a fixture pytest never passes
    /// a parameter (see [`missing_request_param`])
    fn check_request_param(&mut self, attribute: &ast::ExprAttribute) {
        let db = self.db;
        let ast::Expr::Name(receiver) = &*attribute.value else {
            return;
        };
        if attribute.attr.as_str() != "param" {
            return;
        }
        let index = semantic_index(db, self.file);
        let Some(scope) = index.try_expression_scope_id(&ExprRef::Attribute(attribute)) else {
            return;
        };
        let scope_id = scope.to_scope_id(db, self.file);
        let Some(mut receiver_type) =
            infer_complete_scope_types(db, scope_id).try_expression_type(&*attribute.value)
        else {
            return;
        };
        // `request?.param` reads `param` off the `request` that is present
        if attribute.optional
            && self.file.file(db).source_type(db).is_basedpython()
            && let Some(present) = optional_chain_present(db, self.env, receiver_type)
        {
            receiver_type = present.ty;
        }
        self.check_request_param_items(scope, attribute, receiver, receiver_type);
        let Some(function) =
            missing_request_param(db, self.env, scope_id, attribute, receiver, receiver_type)
        else {
            return;
        };
        let Some(builder) = self
            .context(scope)
            .report_lint(&MISSING_REQUEST_PARAM, attribute)
        else {
            return;
        };
        let name = function.name(db);
        if collected_role(db, function) == Some(FunctionFrameworkRole::PytestFixture) {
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

impl<'db> Checks<'db, '_> {
    /// checks what pytest passes the fixture whose `request.param` `attribute` reads, off
    /// `receiver` of type `receiver_type`, at each item it sets the fixture up for, against the
    /// type the read was typed with: the `params` of the fixture's chain at its home (see
    /// [`verification::request_param_values`]). where a source the checker cannot read may pass
    /// it, it is reported as `unverifiable-fixture-type` instead, unless that type is gradual.
    /// every read of a fixture's `request.param` is typed alike, so only the first is reported
    fn check_request_param_items(
        &mut self,
        scope: FileScopeId,
        attribute: &ast::ExprAttribute,
        receiver: &ast::ExprName,
        receiver_type: Type<'db>,
    ) {
        let (db, env) = (self.db, self.env);
        let Some((function, typed)) =
            request_param_site(db, env, self.file, receiver, receiver_type)
        else {
            return;
        };
        if !self.request_params_checked.insert(function) {
            return;
        }
        let gradual = match typed {
            Type::Union(union) => union.elements(db).iter().any(Type::is_dynamic),
            _ => false,
        };
        let mut unverified: Vec<Unread<'db>> = Vec::new();
        let mut reported: Vec<Type<'db>> = Vec::new();
        for (node, test, name, value) in verification::request_param_values(db, function) {
            let values = match value {
                SiteValue::Direct(values) => values,
                SiteValue::Undetermined(unread) => {
                    if !gradual && !unverified.contains(&unread) {
                        unverified.push(unread);
                        let site = Site {
                            function,
                            name: &name,
                            range: attribute.range(),
                            typed,
                            kind: SiteKind::RequestParam,
                        };
                        self.report_unverifiable(scope, &site, &node, test, unread);
                    }
                    continue;
                }
                SiteValue::Fixtures { .. } | SiteValue::Missing => continue,
            };
            let mut passed = Vec::new();
            let mut first = None;
            for value in &values {
                if value.ty.is_dynamic() || value.ty.is_assignable_to(db, env, typed) {
                    continue;
                }
                first.get_or_insert(*value);
                passed.push(value.ty);
            }
            let Some(first) = first else {
                continue;
            };
            let passed = UnionType::from_elements(db, env, passed);
            if reported.contains(&passed) {
                continue;
            }
            reported.push(passed);
            let Some((node_id, binding)) = node_id(db, &node) else {
                continue;
            };
            let Some(builder) = self
                .context(scope)
                .report_lint(&INCONSISTENT_FIXTURE_TYPE, attribute)
            else {
                continue;
            };
            let test_name = infer_definition_types(db, test)
                .function_type(test)
                .map(|test| test.name(db).clone());
            let test_name = test_name.as_ref().map_or("the test", Name::as_str);
            let mut diagnostic = builder.into_diagnostic(format_args!(
                "Fixture `{}` is set up for `{test_name}` collected under `{node_id}`, \
                 where `request.param` is passed `{}`, but its body was typed with `{}`",
                function.name(db),
                passed.display(db, env),
                typed.display(db, env),
            ));
            diagnostic.annotate(
                Annotation::secondary(
                    Span::from(first.definition.program_file(db).file(db)).with_range(first.range),
                )
                .message("value passed here"),
            );
            if let Some(binding) = binding {
                let module = parsed_module(db, binding.python_file(db)).load(db);
                diagnostic.annotate(
                    Annotation::secondary(Span::from(binding.focus_range(db, &module)))
                        .message("pytest collects the test through this name"),
                );
            }
        }
    }
}

impl<'db> Checks<'db, '_> {
    /// checks what `request` gives at each item that runs its requester, a test or a fixture,
    /// against the type the call was typed with, what the requester's home gives the name (see
    /// [`verification::fixture_value_values`]). where a source the checker cannot read may give
    /// it, it is reported as `unverifiable-fixture-type` instead, unless that type is gradual.
    /// every call of one name in one function gives alike, so only the first is reported
    fn check_fixture_value_items(
        &mut self,
        scope: FileScopeId,
        request: &super::fixture_values::FixtureValueRequest<'db>,
    ) {
        let (db, env) = (self.db, self.env);
        let Some(typed) = request.ty else {
            return;
        };
        let function = request.requester;
        let name = &request.name;
        if typed.is_dynamic()
            || typed.has_typevar(db, env)
            || !self.fixture_values_checked.insert((function, name.clone()))
        {
            return;
        }
        let gradual = match typed {
            Type::Union(union) => union.elements(db).iter().any(Type::is_dynamic),
            _ => false,
        };
        let mut unverified: Vec<Unread<'db>> = Vec::new();
        let mut reported: Vec<Type<'db>> = Vec::new();
        for (node, test, value) in verification::fixture_value_values(db, function, name) {
            let (passed, fixture, dynamic, parametrized) = match &value {
                SiteValue::Fixtures { fixtures, dynamic } => {
                    let Some(provided) = provided_type(db, env, &node, fixtures) else {
                        continue;
                    };
                    let provided = match dynamic {
                        Some(_) => UnionType::from_elements(db, env, [Type::unknown(), provided]),
                        None => provided,
                    };
                    (
                        provided,
                        fixtures.first().map(|fixture| fixture.definition),
                        *dynamic,
                        None,
                    )
                }
                SiteValue::Direct(values) => {
                    let passed: Vec<Type<'db>> = values
                        .iter()
                        .map(|value| value.ty)
                        .filter(|ty| !ty.is_dynamic() && !ty.is_assignable_to(db, env, typed))
                        .collect();
                    let first = values.iter().find(|value| {
                        !value.ty.is_dynamic() && !value.ty.is_assignable_to(db, env, typed)
                    });
                    let Some(first) = first else {
                        continue;
                    };
                    (
                        UnionType::from_elements(db, env, passed),
                        None,
                        None,
                        Some(*first),
                    )
                }
                SiteValue::Undetermined(unread) => {
                    if !gradual && !unverified.contains(unread) {
                        unverified.push(*unread);
                        let site = Site {
                            function,
                            name,
                            range: request.range,
                            typed,
                            kind: SiteKind::FixtureValue,
                        };
                        self.report_unverifiable(scope, &site, &node, test, *unread);
                    }
                    continue;
                }
                // pytest passes nothing there
                SiteValue::Missing => continue,
            };
            if passed.is_assignable_to(db, env, typed) || reported.contains(&passed) {
                continue;
            }
            reported.push(passed);
            let Some((node_id, binding)) = node_id(db, &node) else {
                continue;
            };
            let Some(builder) = self
                .context(scope)
                .report_lint(&INCONSISTENT_FIXTURE_TYPE, request.range)
            else {
                continue;
            };
            let test_name = infer_definition_types(db, test)
                .function_type(test)
                .map(|test| test.name(db).clone());
            let test_name = test_name.as_ref().map_or("the test", Name::as_str);
            let item = if test == function.definition(db) {
                format!("`{test_name}` is collected under `{node_id}`")
            } else {
                format!(
                    "Fixture `{}` is set up for `{test_name}` collected under `{node_id}`",
                    function.name(db)
                )
            };
            let mut diagnostic = builder.into_diagnostic(format_args!(
                "{item}, where `getfixturevalue(\"{name}\")` gives `{}`, \
                 but its body was typed with `{}`",
                passed.display(db, env),
                typed.display(db, env),
            ));
            if let Some(fixture) = fixture {
                let module = parsed_module(db, fixture.python_file(db)).load(db);
                diagnostic.annotate(
                    Annotation::secondary(Span::from(fixture.focus_range(db, &module)))
                        .message(format_args!("the `{name}` pytest finds there")),
                );
            }
            if let Some(dynamic) = dynamic {
                let module = parsed_module(db, dynamic.python_file(db)).load(db);
                diagnostic.annotate(
                    Annotation::secondary(Span::from(dynamic.focus_range(db, &module))).message(
                        format_args!("found first where this holds a fixture `{name}`"),
                    ),
                );
            }
            if let Some(value) = parametrized {
                diagnostic.annotate(
                    Annotation::secondary(
                        Span::from(value.definition.program_file(db).file(db))
                            .with_range(value.range),
                    )
                    .message("value passed here"),
                );
            }
            if let Some(binding) = binding {
                let module = parsed_module(db, binding.python_file(db)).load(db);
                diagnostic.annotate(
                    Annotation::secondary(Span::from(binding.focus_range(db, &module)))
                        .message("pytest collects the test through this name"),
                );
            }
        }
    }
}

/// what the fixtures `fixtures`, found for an item of `node`, provide, `None` where one of them
/// provides a type that cannot be derived (see [`fixture_value_type`])
fn provided_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    node: &CollectionNode<'db>,
    fixtures: &[SiteFixture<'db>],
) -> Option<Type<'db>> {
    let provided: Vec<Type<'db>> = fixtures
        .iter()
        .map(|fixture| {
            // what a fixture provides is recovered from its body, whose own requests are typed the
            // same way, so typing them goes as deep as the fixtures go
            stacker::maybe_grow(FIXTURE_STACK_RED_ZONE, FIXTURE_STACK_SIZE, || {
                fixture_value_type(
                    db,
                    env,
                    node.module,
                    fixture.definition,
                    fixture.source,
                    fixture.specialization,
                )
            })
        })
        .collect::<Option<_>>()?;
    Some(UnionType::from_elements(db, env, provided))
}

/// a value site of `function`, at `range`, whose body was typed with `typed`: its parameter
/// `name`, or its `request.param` as pytest sets it up under `name`
struct Site<'db, 'a> {
    function: FunctionType<'db>,
    name: &'a Name,
    range: TextRange,
    typed: Type<'db>,
    kind: SiteKind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SiteKind {
    /// a parameter pytest fills
    Parameter,
    /// a read of `request.param` in a fixture
    RequestParam,
    /// a call of `request.getfixturevalue` naming the site's name
    FixtureValue,
}

/// a source of what pytest passes that the checker cannot read, as a report names it
struct UnreadDescription<'db> {
    /// a clause naming it, following "where"
    description: String,
    /// where it is written, where that is one place
    location: Option<(ProgramFile<'db>, TextRange)>,
}

/// how a report names `unread`, which leaves what pytest passes `name` undetermined, `None` where
/// it is a binding of a dynamic value, a source that is read (see
/// [`fixtures::unread_fixture_source`])
fn describe_unread<'db>(
    db: &'db dyn Db,
    unread: Unread<'db>,
    name: &Name,
) -> Option<UnreadDescription<'db>> {
    let at = |definition: Definition<'db>| {
        let module = parsed_module(db, definition.python_file(db)).load(db);
        Some((
            definition.program_file(db),
            definition.focus_range(db, &module).range(),
        ))
    };
    let (description, location) = match unread {
        Unread::Fixtures(scope) => {
            let (search_scope, holder) = match scope {
                UnreadScope::Module(module) => (
                    Some(fixtures::FixtureSearchScope::Scope(global_scope(
                        db, module,
                    ))),
                    relative_path(db, module),
                ),
                UnreadScope::Class(class) => (
                    original_class_type(db, class).map(fixtures::FixtureSearchScope::Class),
                    definition_name(db, class),
                ),
            };
            match search_scope {
                Some(search_scope) => {
                    let source = fixtures::unread_fixture_source(db, search_scope, name);
                    if source.dynamic {
                        return None;
                    }
                    (
                        format!("`{holder}` may hold a fixture `{name}` the checker does not read"),
                        source.binding.and_then(at),
                    )
                }
                None => (
                    format!("the class `{holder}` is not read, and may give `{name}` any fixture"),
                    match scope {
                        UnreadScope::Class(class) => at(class),
                        UnreadScope::Module(_) => None,
                    },
                ),
            }
        }
        Unread::Plugins(module) => {
            let unreadable = plugins::session_plugins(db, module)
                .iter()
                .find_map(|session| session.unreadable());
            (
                match unreadable {
                    Some(unreadable) => {
                        format!("a plugin of the session may provide `{name}`, and {unreadable}")
                    }
                    None => format!("which plugin's fixture `{name}` pytest uses is not known"),
                },
                None,
            )
        }
        Unread::Conftest(conftest) => (
            format!(
                "`{}` gives `{name}` only in the runs that load it",
                relative_path(db, conftest)
            ),
            None,
        ),
        Unread::Marks {
            holder,
            file,
            expression,
        } => {
            let description = match holder {
                Some(holder) if matches!(holder.kind(db), DefinitionKind::Function(_)) => {
                    format!(
                        "a decorator of `{}` that is not read may apply a mark passing `{name}`",
                        definition_name(db, holder)
                    )
                }
                Some(holder) => format!(
                    "a mark or decorator of `{}` that is not read may pass `{name}`",
                    definition_name(db, holder)
                ),
                None => format!(
                    "a mark of the `pytestmark` of `{}` that is not read may pass `{name}`",
                    relative_path(db, file)
                ),
            };
            let location = match (expression, holder) {
                (Some(expression), _) => Some((file, expression)),
                (None, Some(holder)) => at(holder),
                (None, None) => None,
            };
            (description, location)
        }
        Unread::FunctionMarks(function) => (
            format!(
                "a `parametrize` mark of `{}` whose names are not read may pass `{name}`",
                definition_name(db, function)
            ),
            at(function),
        ),
        Unread::MarkValues => (
            format!("a `parametrize` mark passes `{name}` values that are not read"),
            None,
        ),
        Unread::GenerateTests(Some(UnreadScope::Module(module))) => (
            format!(
                "a `pytest_generate_tests` hook of `{}` may parametrize `{name}`",
                relative_path(db, module)
            ),
            None,
        ),
        Unread::GenerateTests(Some(UnreadScope::Class(class))) => (
            format!(
                "a `pytest_generate_tests` hook of `{}` may parametrize `{name}`",
                definition_name(db, class)
            ),
            at(class),
        ),
        Unread::GenerateTests(None) => (
            format!("a `pytest_generate_tests` hook of a plugin may parametrize `{name}`"),
            None,
        ),
        Unread::ClassPatch(class) => (
            format!(
                "a `mock.patch` of `{}` may pass `{name}` a mock",
                definition_name(db, class)
            ),
            at(class),
        ),
        Unread::Class(class) => (
            format!(
                "the class `{}` is not read, and may give `{name}` any fixture",
                definition_name(db, class)
            ),
            at(class),
        ),
        Unread::UnseenClass(binding) => (
            format!(
                "a class the checker does not see is collected there, and may give `{name}` any \
                 fixture"
            ),
            binding.and_then(at),
        ),
        Unread::ItemHook(Some(conftest)) => (
            format!(
                "a `pytest_pycollect_makeitem` hook of `{}` may make the item in pytest's place",
                relative_path(db, conftest)
            ),
            None,
        ),
        Unread::ItemHook(None) => (
            "a `pytest_pycollect_makeitem` hook of a plugin may make the item in pytest's place"
                .to_string(),
            None,
        ),
        Unread::CallHook(Some(conftest)) => (
            format!(
                "a `pytest_pyfunc_call` hook of `{}` calls the test in pytest's place, and may \
                 pass `{name}` any value",
                relative_path(db, conftest)
            ),
            None,
        ),
        Unread::CallHook(None) => (
            format!(
                "a `pytest_pyfunc_call` hook of a plugin calls the test in pytest's place, and \
                 may pass `{name}` any value"
            ),
            None,
        ),
        Unread::Signature(function) => {
            ("the test's signature is not read".to_string(), at(function))
        }
        Unread::Parametrization(fixture) => (
            format!(
                "the parametrization of fixture `{}` of `{}` is not read",
                definition_name(db, fixture),
                relative_path(db, fixture.program_file(db))
            ),
            at(fixture),
        ),
        Unread::Unsettled => (
            format!("which fixture pytest gives `{name}` is not known"),
            None,
        ),
    };
    Some(UnreadDescription {
        description,
        location,
    })
}

/// the name `definition` binds, a class or a function
fn definition_name<'db>(db: &'db dyn Db, definition: Definition<'db>) -> String {
    definition
        .place(db)
        .as_symbol()
        .map(|symbol| {
            place_table(db, definition.scope(db))
                .symbol(symbol)
                .name()
                .to_string()
        })
        .unwrap_or_else(|| "a binding".to_string())
}

/// where a value pytest passes at an item comes from
#[derive(Clone, Copy)]
enum Passed<'db> {
    /// a fixture, the first of those pytest may find, and a binding of a dynamic value nearer than
    /// it that may hold a fixture of the name
    Fixture {
        fixture: Option<Definition<'db>>,
        dynamic: Option<Definition<'db>>,
    },
    /// a `parametrize` mark of the item, of which the first value that does not fit
    Parametrized(PassedValue<'db>),
}
