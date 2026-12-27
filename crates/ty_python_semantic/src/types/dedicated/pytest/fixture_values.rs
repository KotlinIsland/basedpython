//! what `request.getfixturevalue("name")` returns, and where it certainly fails
//!
//! pytest looks the name up as the call runs, from the node the test is collected under, as it
//! looks up a parameter of that name of the test or the fixture whose `request` it is
//! (`FixtureRequest._get_active_fixturedef`). a name a `parametrize` mark passes the test directly
//! is the mark's value
//!
//! where it finds no fixture it raises `FixtureLookupError` at the call, which code may catch, so
//! a call is reported only where that certainly fails the test: the call runs whenever the
//! function runs on past what comes before it, outside any `try` and any `with`, and pytest does
//! not expect the test to fail, as an `xfail` mark has it do
//!
//! ```py
//! def test_query(request):
//!     request.getfixturevalue("missing")  # fails the test
//!     try:
//!         request.getfixturevalue("optional")  # caught
//!     except pytest.FixtureLookupError:
//!         pass
//! ```

use ruff_db::parsed::parsed_module;
use ruff_python_ast::name::Name;
use ruff_python_ast::statement_visitor::{StatementVisitor, walk_stmt};
use ruff_python_ast::visitor::{Visitor, walk_expr};
use ruff_python_ast::{self as ast};
use ruff_text_size::{Ranged, TextRange};
use ty_python_core::definition::Definition;
use ty_python_core::scope::{NodeWithScopeRef, ScopeId};
use ty_python_core::semantic_index;

use super::chains::may_ask_for;
use super::closure::{fixture_closure, home_fixture_closure};
use super::fixtures::fixture_declaration;
use super::nodes::{
    CollectionNode, NodeTests, fixture_may_be_used, fixture_nodes, home_node, may_be_skipped,
    module_collection, test_nodes,
};
use super::values::{ParamsDeclaration, direct_values, home_direct_values, params_declaration};
use super::{
    FixtureLookup, FixtureResolution, UnknownFixture, literal_requests, marks_may_be_unread,
    may_be_xfailed, may_use_fixture_name, missing_under, parametrized_names, passed_request,
    passed_type, resolution_of, values,
};
use super::{RoleReading, collected_role};
use crate::Db;
use crate::types::dedicated::role::FunctionFrameworkRole;
use crate::types::infer::infer_definition_types;
use crate::types::{FunctionType, ProgramEnvironment, Type};

/// what pytest gives a call of `FixtureRequest.getfixturevalue` that names a fixture with a string
pub(in crate::types) struct FixtureValueRequest<'db> {
    /// the test or the fixture whose `request` it is called on
    pub(in crate::types) requester: FunctionType<'db>,
    /// the string naming the fixture: the range of its content, or of the whole string where it is
    /// written in several parts
    pub(in crate::types) range: TextRange,
    pub(in crate::types) name: Name,
    /// the type of what it returns, `None` where the checker cannot tell
    pub(in crate::types) ty: Option<Type<'db>>,
    /// how pytest certainly fails the call, where it does
    pub(in crate::types) unknown: Option<UnknownFixture<'db>>,
}

/// what `call`, made in `scope` on a callee of type `callee`, returns, when it calls
/// `FixtureRequest.getfixturevalue` on the `request` pytest gives a test or a fixture, with a
/// string literal (see the module docs). `None` anywhere else, and where the checker cannot tell
pub(in crate::types) fn getfixturevalue_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    scope: ScopeId<'db>,
    call: &ast::ExprCall,
    callee: Type<'db>,
) -> Option<Type<'db>> {
    getfixturevalue_request(db, env, scope, call, callee, Reading::Type)?.ty
}

/// what pytest gives `call`, made in `scope` on a callee of type `callee`, when it calls
/// `FixtureRequest.getfixturevalue` on the `request` pytest gives a test or a fixture, with a
/// string literal, and where that certainly fails (see the module docs)
pub(super) fn fixture_value_request<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    scope: ScopeId<'db>,
    call: &ast::ExprCall,
    callee: Type<'db>,
) -> Option<FixtureValueRequest<'db>> {
    getfixturevalue_request(db, env, scope, call, callee, Reading::TypeAndFailure)
}

/// what [`getfixturevalue_type`] gives `call`, with the test or the fixture whose `request` it is
/// called on: what its body is typed with, read at its home
pub(super) fn home_fixture_value_request<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    scope: ScopeId<'db>,
    call: &ast::ExprCall,
    callee: Type<'db>,
) -> Option<FixtureValueRequest<'db>> {
    getfixturevalue_request(db, env, scope, call, callee, Reading::Type)
}

fn getfixturevalue_request<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    scope: ScopeId<'db>,
    call: &ast::ExprCall,
    callee: Type<'db>,
    reading: Reading,
) -> Option<FixtureValueRequest<'db>> {
    if !may_be_getfixturevalue(db, callee) {
        return None;
    }
    let getfixturevalue = literal_requests::getfixturevalue_definition(db, env)?;
    let roles = reading.roles();
    let called =
        literal_requests::getfixturevalue_call(db, scope, call, callee, getfixturevalue, roles)?;
    let function = called.requester?;
    let ast::Expr::StringLiteral(literal) = called.argument? else {
        return None;
    };
    let name = Name::new(literal.value.to_str());
    let range = match literal.value.as_slice() {
        [part] => ast::StringLikePart::String(part).content_range(),
        _ => literal.range(),
    };
    let value = named_value(db, env, function, &name, reading, || {
        roles.lookup(db, function, &name).clone()
    });
    let unknown = value
        .failure
        .filter(|_| fails_where_evaluated(db, function, scope, call.range()));
    Some(FixtureValueRequest {
        requester: function,
        range,
        name,
        ty: value.ty,
        unknown,
    })
}

/// whether `callee` may be pytest's `FixtureRequest.getfixturevalue`, read by its name: every call
/// of every module is asked about, and only a function of this name may be it
fn may_be_getfixturevalue<'db>(db: &'db dyn Db, callee: Type<'db>) -> bool {
    let elements = match callee {
        Type::Union(union) => union.elements(db).to_vec(),
        Type::Intersection(intersection) => intersection.positive(db).iter().copied().collect(),
        callee => vec![callee],
    };
    elements.into_iter().any(|element| {
        let function = match element {
            Type::FunctionLiteral(function) => Some(function),
            Type::BoundMethod(method) => method.function(db),
            _ => None,
        };
        function.is_some_and(|function| function.name(db) == "getfixturevalue")
    })
}

/// whether `callee` is pytest's `FixtureRequest.getfixturevalue`, which pytest documents calling
/// for its side effect, setting the fixture up
pub(in crate::types) fn is_getfixturevalue<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    callee: Type<'db>,
) -> bool {
    may_be_getfixturevalue(db, callee)
        && literal_requests::getfixturevalue_definition(db, env).is_some_and(|getfixturevalue| {
            literal_requests::called_getfixturevalue(db, callee, getfixturevalue).is_some()
        })
}

/// what a reader of a request made as `getfixturevalue` makes it asks for: the type of what it
/// gives, as inference does, or also how pytest fails it, as the check pass does
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Reading {
    Type,
    TypeAndFailure,
}

impl Reading {
    /// how the role of a function is read: at its home for its body's type, and under every node
    /// that may collect it where its failure is reported
    fn roles(self) -> RoleReading {
        match self {
            Reading::Type => RoleReading::Home,
            Reading::TypeAndFailure => RoleReading::Collected,
        }
    }
}

/// what a request of `name` by `function` gives, as `getfixturevalue` makes it
pub(super) struct NamedValue<'db> {
    /// the type of what it gives, `None` where the checker cannot tell
    pub(super) ty: Option<Type<'db>>,
    /// how pytest fails the request, where it certainly does wherever it is made. `None` for a
    /// [`Reading::Type`]
    pub(super) failure: Option<UnknownFixture<'db>>,
}

/// what a request of `name`, made by `function` as `getfixturevalue` makes it, gives: the values of
/// a `parametrize` mark that passes a test the name directly, and otherwise what `lookup` finds
///
/// a [`Reading::Type`] reads the marks, the fixtures and pytest's request order at the function's
/// home, where it is written, as its body is typed with what this gives
pub(super) fn named_value<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    function: FunctionType<'db>,
    name: &Name,
    reading: Reading,
    lookup: impl FnOnce() -> FixtureLookup<'db>,
) -> NamedValue<'db> {
    let undetermined = NamedValue {
        ty: None,
        failure: None,
    };
    let is_test = reading.roles().role(db, function) == Some(FunctionFrameworkRole::PytestTest);
    if is_test {
        let direct = match reading {
            Reading::Type => home_direct_values(db, function.definition(db), name),
            Reading::TypeAndFailure => direct_values(db, function.definition(db), name),
        };
        match direct {
            Some(values::DirectValues::Read(values)) => {
                return NamedValue {
                    ty: passed_type(db, env, values.iter().map(|value| value.ty)),
                    failure: None,
                };
            }
            Some(values::DirectValues::Unread) => return undetermined,
            None if parametrized_names(db, function).may_pass(name) => return undetermined,
            None => {}
        }
    }
    let lookup = lookup();
    // a fixture asking for its own name with none of it to override asks for itself, which pytest
    // refuses as a recursive dependency, and gives nothing
    if matches!(lookup, FixtureLookup::Missing)
        && fixture_declaration(db, function.definition(db))
            .as_ref()
            .is_some_and(|declaration| declaration.is_named(function.name(db), name))
    {
        return undetermined;
    }
    let failure = match (reading, &lookup) {
        (Reading::Type, _) => None,
        (Reading::TypeAndFailure, FixtureLookup::Missing) => Some(UnknownFixture::Anywhere),
        (Reading::TypeAndFailure, _) => missing_under(db, function, name)
            .map(|(node, binding)| UnknownFixture::Under(node, binding)),
    };
    if let FixtureLookup::Found(found) = &lookup {
        // a fixture declared with `params` is given one only for a test that parametrizes it,
        // which pytest does only for a name the test asks for before it runs
        let params = found
            .iter()
            .map(|(fixture, _)| params_declaration(db, *fixture))
            .reduce(ParamsDeclaration::or)
            .unwrap_or(ParamsDeclaration::None);
        if params != ParamsDeclaration::None {
            // the names a test may ask for before it runs, `None` where they are not bounded
            let closure = match (is_test, reading) {
                (false, _) => None,
                (true, Reading::Type) => home_fixture_closure(db, function),
                (true, Reading::TypeAndFailure) => fixture_closure(db, function),
            };
            match closure {
                Some(closure) if closure.contains(name) => {}
                Some(_) => {
                    return NamedValue {
                        ty: None,
                        failure: (reading == Reading::TypeAndFailure
                            && params == ParamsDeclaration::Certain)
                            .then_some(UnknownFixture::NoParameter),
                    };
                }
                None => return undetermined,
            }
        }
        // a fixture asking, through the fixtures it asks for, for the one asking for it takes part
        // in a cycle, which pytest refuses, and whose value the checker does not follow
        if !is_test {
            let definition = function.definition(db);
            let asks_back = |node: &CollectionNode<'db>| {
                found
                    .iter()
                    .any(|(fixture, _)| may_ask_for(db, node, *fixture, definition))
            };
            let cyclic = match reading {
                Reading::Type => asks_back(&home_node(db, definition)),
                Reading::TypeAndFailure => fixture_nodes(db, definition)
                    .iter()
                    .any(|(node, _)| asks_back(node)),
            };
            if cyclic {
                return undetermined;
            }
        }
    }
    let file = env.program_file_of(db, function.file(db));
    let passed = matches!(lookup, FixtureLookup::Request)
        .then(|| passed_request(db, env, function, reading.roles()))
        .flatten();
    let ty = match resolution_of(db, env, file, &lookup) {
        FixtureResolution::Resolved(_) if passed.is_some() => passed,
        FixtureResolution::Resolved(resolved) => resolved.provided_type,
        FixtureResolution::Undetermined | FixtureResolution::Missing => None,
    };
    NamedValue { ty, failure }
}

/// whether an exception the expression at `expression`, evaluated in `scope` on the `request` of
/// `function`, raises certainly fails the tests that run it: it is evaluated whenever the function
/// runs (see [`evaluated_whenever_run`]), and pytest may neither skip the test nor expect it to
/// fail (see the module docs)
pub(super) fn fails_where_evaluated<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
    scope: ScopeId<'db>,
    expression: TextRange,
) -> bool {
    evaluated_whenever_run(db, function, scope, expression)
        && !may_be_expected_to_fail(db, function)
}

/// whether the expression at `expression`, in `scope`, is evaluated whenever `function` runs on
/// past what comes before it: in the function's own body, outside any `try` and any `with`, and
/// after nothing that may return. this reads only the function's syntax
pub(super) fn evaluated_whenever_run<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
    scope: ScopeId<'db>,
    expression: TextRange,
) -> bool {
    let module = parsed_module(db, function.python_file(db)).load(db);
    let node = function.node(db, function.file(db), &module);
    let index = semantic_index(db, function.program_file(db));
    if index.node_scope(NodeWithScopeRef::Function(node)) != scope.file_scope_id(db) {
        return false;
    }
    let Some(position) = node
        .body
        .iter()
        .position(|statement| statement.range().contains_range(expression))
    else {
        return false;
    };
    let statement = &node.body[position];
    // what comes before may return before the expression is evaluated
    let mut returns = Returns::default();
    for before in &node.body[..position] {
        returns.visit_stmt(before);
    }
    !returns.found && runs_unconditionally(statement, expression)
}

/// whether `statement`, a statement of a function's body, evaluates the expression at `target`
/// whenever it runs: an expression, an assignment or a `return`, where the expression is no operand
/// a condition decides on. an `assert` runs nothing under `python -O`
fn runs_unconditionally(statement: &ast::Stmt, target: TextRange) -> bool {
    let mut finder = Unconditional {
        target,
        conditional: false,
        found: None,
    };
    match statement {
        ast::Stmt::Expr(expression) => finder.visit_expr(&expression.value),
        ast::Stmt::Assign(assign) => {
            finder.visit_expr(&assign.value);
            for target in &assign.targets {
                finder.visit_expr(target);
            }
        }
        // the annotation of a local is never evaluated
        ast::Stmt::AnnAssign(assign) => {
            if let Some(value) = &assign.value {
                finder.visit_expr(value);
            }
            finder.visit_expr(&assign.target);
        }
        ast::Stmt::AugAssign(assign) => {
            finder.visit_expr(&assign.value);
            finder.visit_expr(&assign.target);
        }
        ast::Stmt::Return(ret) => {
            if let Some(value) = &ret.value {
                finder.visit_expr(value);
            }
        }
        _ => return false,
    }
    finder.found == Some(true)
}

/// finds whether an expression is evaluated whenever the expression around it is
struct Unconditional {
    target: TextRange,
    /// whether what is visited is evaluated only on a condition
    conditional: bool,
    /// whether the expression is evaluated whenever, once it is found
    found: Option<bool>,
}

impl Unconditional {
    fn visit_conditionally(&mut self, expression: &ast::Expr) {
        let outer = std::mem::replace(&mut self.conditional, true);
        self.visit_expr(expression);
        self.conditional = outer;
    }
}

impl<'ast> Visitor<'ast> for Unconditional {
    fn visit_expr(&mut self, expression: &'ast ast::Expr) {
        if self.found.is_some() || !expression.range().contains_range(self.target) {
            return;
        }
        match expression {
            expression if expression.range() == self.target => {
                self.found = Some(!self.conditional);
            }
            ast::Expr::BoolOp(bool_op) => {
                if let Some((first, rest)) = bool_op.values.split_first() {
                    self.visit_expr(first);
                    for value in rest {
                        self.visit_conditionally(value);
                    }
                }
            }
            ast::Expr::If(if_expression) => {
                self.visit_expr(&if_expression.test);
                self.visit_conditionally(&if_expression.body);
                self.visit_conditionally(&if_expression.orelse);
            }
            // a chained comparison stops at the first that fails
            ast::Expr::Compare(compare) => {
                for (index, operand) in compare.operands.iter().enumerate() {
                    if index < 2 {
                        self.visit_expr(operand);
                    } else {
                        self.visit_conditionally(operand);
                    }
                }
            }
            ast::Expr::Lambda(_)
            | ast::Expr::ListComp(_)
            | ast::Expr::SetComp(_)
            | ast::Expr::DictComp(_)
            | ast::Expr::Generator(_) => self.found = Some(false),
            _ => walk_expr(self, expression),
        }
    }
}

/// finds a `return` in statements, outside the functions and classes they define
#[derive(Default)]
struct Returns {
    found: bool,
}

impl<'ast> StatementVisitor<'ast> for Returns {
    fn visit_stmt(&mut self, statement: &'ast ast::Stmt) {
        match statement {
            ast::Stmt::Return(_) => self.found = true,
            ast::Stmt::FunctionDef(_) | ast::Stmt::ClassDef(_) => {}
            _ => walk_stmt(self, statement),
        }
    }
}

/// whether pytest may expect a test that runs `function`, a test or a fixture, to fail, or may not
/// run it: an `xfail` mark may apply to it, pytest may skip it (see [`may_be_skipped`]), or its
/// marks are not all read. for a fixture, no test may use it, or a test that may use it is one of
/// those. a `skipif` mark skips on a condition read at runtime, so any skip mark counts
fn may_be_expected_to_fail<'db>(db: &'db dyn Db, function: FunctionType<'db>) -> bool {
    let definition = function.definition(db);
    match collected_role(db, function) {
        Some(FunctionFrameworkRole::PytestTest) => {
            test_nodes(db, definition).iter().any(|(node, _)| {
                may_be_xfailed(db, node, definition)
                    || may_be_skipped(db, node, definition)
                    || marks_may_be_unread(db, node, definition)
            })
        }
        // a fixture no test may use is never set up
        Some(FunctionFrameworkRole::PytestFixture) => {
            let name = fixture_declaration(db, definition)
                .as_ref()
                .and_then(|declaration| declaration.certain_name(function.name(db)).cloned());
            !fixture_may_be_used(db, definition)
                || fixture_nodes(db, definition).iter().any(|(node, _)| {
                    module_collection(db, node.module)
                        .nodes
                        .iter()
                        .filter(|tests| tests.node() == node)
                        .flat_map(NodeTests::tests)
                        // whether a test may use the fixture is asked last, as that infers the
                        // test's decorators
                        .any(|test| {
                            (may_be_xfailed(db, node, test) || may_be_skipped(db, node, test))
                                && test_may_use(db, test, name.as_ref())
                        })
                })
        }
        Some(FunctionFrameworkRole::Composable) | None => true,
    }
}

/// whether the test `test` may use the fixture pytest finds under `name`, which is any where the
/// name is not known
fn test_may_use<'db>(db: &'db dyn Db, test: Definition<'db>, name: Option<&Name>) -> bool {
    let Some(name) = name else {
        return true;
    };
    infer_definition_types(db, test)
        .function_type(test)
        .is_none_or(|test| may_use_fixture_name(db, test, name))
}
