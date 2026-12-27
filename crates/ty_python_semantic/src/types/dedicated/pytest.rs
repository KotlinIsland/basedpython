//! dedicated pytest support — the fixture injection registry
//!
//! pytest fills a test or fixture parameter by *name* from a scoped registry
//! of fixture providers: the function's own module, then the `conftest.py`
//! chain from its directory up to the project, then the plugins registered
//! for the session, pytest's own among them. no ordinary checker validates
//! this, so a parameter annotated with a type that drifts from the fixture's
//! real type checks the body against a lie, and a renamed fixture leaves a request that only fails at
//! collection time. an *unannotated* parameter is the common case, and
//! nothing else in the language can type it: only the registry knows what
//! pytest will bind, so [`injected_parameter_type`] supplies it.
//!
//! detection is semantic: a function is a fixture because a decorator
//! resolves to `_pytest.fixtures.fixture` (`KnownFunction::PytestFixture`) or
//! pytest-asyncio's `fixture`, which applies it, through any alias or re-export. a plugin's fixtures, pytest's builtin ones
//! included, are found by [`fixtures`] among the plugins [`plugins`] says the
//! session registers, and typed from their declarations, so an upgrade of one
//! updates them for free. see `docs/basedpython/frameworks/pytest.md`

use indexmap::map::Entry;
use ruff_db::diagnostic::{Annotation, Span};
use ruff_db::files::{File, FilePath};
use ruff_db::parsed::parsed_module;
use ruff_db::system::SystemPath;
use ruff_python_ast::name::Name;
use ruff_python_ast::statement_visitor::{StatementVisitor, walk_stmt};
use ruff_python_ast::{self as ast, HasNodeIndex};
use ruff_text_size::{Ranged, TextLen, TextRange, TextSize};
use rustc_hash::FxHashSet;
use ty_module_resolver::{KnownModule, file_to_module};
use ty_python_core::definition::{Definition, DefinitionKind};
use ty_python_core::scope::{NodeWithScopeRef, ScopeId, ScopeKind};
use ty_python_core::{ProgramFile, global_scope, place_table, semantic_index};

use crate::place::known_module_symbol;
use crate::types::class::implicit_attribute_type;
use crate::types::context::{InferContext, LintDiagnosticGuardBuilder};
use crate::types::dedicated::role::{FunctionFrameworkRole, function_framework_role};
use crate::types::diagnostic::{
    CYCLIC_FIXTURE_DEPENDENCY, INVALID_PARAMETRIZE, MARKED_FIXTURE, TypeCheckDiagnostics,
    UNKNOWN_FIXTURE, UNKNOWN_MARK, UNREADABLE_NAMING_PATTERN,
};
use crate::types::generics::Specialization;
use crate::types::infer::{function_known_decorators, infer_definition_types, original_class_type};
use crate::types::{
    ClassBase, FunctionType, KnownClass, KnownFunction, Signature, Type, definition_expression_type,
};
use crate::types::{ProgramEnvironment, UnionType};
use crate::{Db, FxIndexMap};

/// a pytest fixture provider resolved for a requested parameter name.
pub(in crate::types) struct ResolvedFixture<'db> {
    /// the type a parameter bound to this fixture receives, with generator
    /// unwrapping applied. `None` means the fixture's type could not be
    /// derived (unannotated / gradual), so a parameter bound to it is not
    /// checked
    provided_type: Option<Type<'db>>,
    /// the fixture's defining function, for a secondary annotation pointing
    /// at it. `None` for the special `request` fixture, which has no source
    /// definition. of several equally viable plugin fixtures, the first
    definition: Option<Definition<'db>>,
}

/// the values two fixtures provide where the class attribute `definition` declares one and
/// overrides the attribute `overridden` declares, of the same `name`, which declares the other
/// (see [`fixture_value_type`]). a value that cannot be derived is `None`
#[derive(Clone, Copy, Debug)]
pub(in crate::types) struct FixtureOverride<'db> {
    pub(in crate::types) provided: Option<Type<'db>>,
    pub(in crate::types) overridden: Option<Type<'db>>,
}

/// how the fixture the class attribute `definition` declares overrides the fixture the
/// attribute `overridden` of a base class declares, both bound to `name`, or `None` where either
/// is no fixture. `overridden_specialization` is the base class's specialization as the subclass
/// inherits it, which solves the base's type variables in what its fixture provides
///
/// pytest never calls a fixture through the attribute: it calls the function the fixture of the
/// name nearest the test wraps, passing each parameter by its name, and a test written against
/// the fixture overridden is passed what the override provides. so the values provided are all
/// that is compared, and only where the two have the same fixture name: one of another name takes
/// the overridden fixture's place in the class, which a test asking for the overridden name no
/// longer finds there
pub(in crate::types) fn fixture_override<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    definition: Definition<'db>,
    overridden: Definition<'db>,
    overridden_specialization: Option<Specialization<'db>>,
    name: &Name,
) -> Option<FixtureOverride<'db>> {
    let declaration = fixtures::fixture_declaration(db, definition).as_ref()?;
    let overridden_declaration = fixtures::fixture_declaration(db, overridden).as_ref()?;
    // a fixture whose function is not known, as one over a decorator other than a `staticmethod`
    // or `classmethod` is, is compared as the attribute it is
    fixtures::fixture_function(db, definition)?;
    fixtures::fixture_function(db, overridden)?;
    let request_file = definition.program_file(db);
    let provided = |definition: Definition<'db>, specialization: Option<Specialization<'db>>| {
        let source = if is_installed(db, definition.program_file(db)) {
            FixtureSource::InstalledPlugin
        } else {
            FixtureSource::Project
        };
        fixture_value_type(db, env, request_file, definition, source, specialization)
    };
    let same_name = declaration
        .certain_name(name)
        .is_some_and(|fixture| overridden_declaration.certain_name(name) == Some(fixture));
    Some(if same_name {
        FixtureOverride {
            provided: provided(definition, None),
            overridden: provided(overridden, overridden_specialization),
        }
    } else {
        FixtureOverride {
            provided: None,
            overridden: None,
        }
    })
}

/// `true` if `function` is decorated with `@pytest.fixture` (bare or called).
pub(in crate::types) fn is_fixture_function<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
) -> bool {
    is_fixture_definition(db, function.definition(db))
}

/// `true` if the function `definition` defines is decorated with `@pytest.fixture` (bare or
/// called)
pub(in crate::types) fn is_fixture_definition<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
) -> bool {
    let DefinitionKind::Function(function) = definition.kind(db) else {
        return false;
    };
    let module = parsed_module(db, definition.python_file(db)).load(db);
    let node = function.node(&module);
    if node.decorator_list.is_empty() {
        return false;
    }
    // the decorators are read without being applied: applying one reads the function's signature,
    // and a return type recovered from the body infers the body, whose parameters are typed by
    // whether the function is a fixture
    let types = function_known_decorators(db, definition);

    node.decorator_list.iter().any(|decorator| {
        let marker = match &decorator.expression {
            // `@pytest.fixture(scope=..., name=...)`: the marker is the callee
            ast::Expr::Call(call) => call.func.as_ref(),
            // `@pytest.fixture`
            expression => expression,
        };
        types
            .expression_type(marker)
            .is_some_and(|ty| is_pytest_fixture(db, ty))
    })
}

fn is_pytest_fixture<'db>(db: &'db dyn Db, ty: Type<'db>) -> bool {
    matches!(
        ty,
        Type::FunctionLiteral(function)
            if function.known(db).is_some_and(KnownFunction::declares_pytest_fixture)
    )
}

/// the `conftest.py` files a request of `request_file` is looked up in after its own module,
/// nearest first, each with whether every session that may run the file loads it
///
/// pytest loads the ones from the test's directory up to its configuration file's directory, or
/// its `--confcutdir`, and none under `--noconftest` (see [`plugins::SessionPlugins::conftests`]).
/// a run of a directory above may use a configuration further out, and load other conftests
#[salsa::tracked(returns(deref), heap_size = ruff_memory_usage::heap_size)]
fn searched_conftests<'db>(
    db: &'db dyn Db,
    request_file: ProgramFile<'db>,
) -> Box<[(ProgramFile<'db>, bool)]> {
    let _home = project::HomeComputation::enter("pytest::searched_conftests");
    let env = ProgramEnvironment::from_file(request_file);
    let sessions = plugins::session_plugins(db, request_file);
    let mut conftests: Vec<ProgramFile<'db>> = Vec::new();
    for session in sessions {
        for conftest in session.conftests() {
            if *conftest != request_file && !conftests.contains(conftest) {
                conftests.push(*conftest);
            }
        }
    }
    // each is in the request file's directory or one above it, so the nearest is the deepest
    conftests.sort_by_key(|conftest| {
        std::cmp::Reverse(
            conftest
                .file(db)
                .path(db)
                .as_system_path()
                .map_or(0, |path| path.components().count()),
        )
    });
    conftests
        .into_iter()
        .map(|conftest| {
            let loaded_by_every_session = sessions.iter().all(|session| {
                session.loads_conftests_certainly() && session.conftests().contains(&conftest)
            });
            (
                env.program_file_of(db, conftest.file(db)),
                loaded_by_every_session,
            )
        })
        .collect()
}

/// what a fixture request resolves to
pub(in crate::types) enum FixtureResolution<'db> {
    Resolved(ResolvedFixture<'db>),
    /// no fixture the checker can read is named so, but a plugin of the session that it cannot
    /// read may provide one, so the request is neither typed nor reported
    Undetermined,
    /// no fixture is named so
    Missing,
}

/// the stack left below which typing a fixture's value moves to a new stack segment, which has to
/// hold one step down a chain of fixtures that request each other, with the inference between two
/// steps (see [`resolve_fixture`])
const FIXTURE_STACK_RED_ZONE: usize = 1024 * 1024;

/// the size of each stack segment typing a fixture's value moves to
const FIXTURE_STACK_SIZE: usize = 16 * 1024 * 1024;

/// resolve the fixture named `name` that `function` requests, and the type it provides (see
/// [`lookup_fixture`])
pub(in crate::types) fn resolve_fixture<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    function: FunctionType<'db>,
    name: &Name,
) -> FixtureResolution<'db> {
    let file = env.program_file_of(db, function.file(db));
    resolution_of(db, env, file, lookup_fixture(db, function, name))
}

/// what `lookup`, of a request a function of `request_file` makes, resolves to, with the type the
/// fixtures found provide
fn resolution_of<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: ProgramFile<'db>,
    lookup: &FixtureLookup<'db>,
) -> FixtureResolution<'db> {
    match lookup {
        FixtureLookup::Found(fixtures) => {
            let provided: Option<Vec<_>> = fixtures
                .iter()
                .flat_map(|(definition, found)| {
                    found
                        .readings()
                        .map(move |(source, specialization)| (*definition, source, specialization))
                })
                .map(|(definition, source, specialization)| {
                    // what a fixture provides is recovered from its body, whose own requests are
                    // typed the same way, so typing them goes as deep as the fixtures go
                    stacker::maybe_grow(FIXTURE_STACK_RED_ZONE, FIXTURE_STACK_SIZE, || {
                        fixture_value_type(db, env, file, definition, source, specialization)
                    })
                })
                .collect();
            FixtureResolution::Resolved(ResolvedFixture {
                provided_type: provided.map(|provided| UnionType::from_elements(db, env, provided)),
                definition: fixtures.first().map(|(definition, _)| *definition),
            })
        }
        // `request` is injected by pytest itself rather than defined as a fixture function; its
        // type is `FixtureRequest`
        FixtureLookup::Request => FixtureResolution::Resolved(ResolvedFixture {
            provided_type: request_instance(db, env, "FixtureRequest"),
            definition: None,
        }),
        FixtureLookup::Undetermined(_) => FixtureResolution::Undetermined,
        FixtureLookup::Missing => FixtureResolution::Missing,
    }
}

/// an instance of the class `name` of pytest's own requests, where the installed pytest has it
fn request_instance<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    name: &str,
) -> Option<Type<'db>> {
    known_module_symbol(db, env, KnownModule::PytestFixtures, name)
        .place
        .ignore_possibly_undefined()
        .and_then(|request| request.to_instance_approximation(db, env))
}

/// the `request` pytest passes `function`: a `SubRequest` when it is a fixture and a `TopRequest`
/// when it is a test. both are private subclasses of `FixtureRequest`, the public class an
/// unannotated `request` is typed as, so they are read only for an annotation and for
/// `request.getfixturevalue("request")`. `None` where `function`, whose role `roles` reads, is
/// neither, or the installed pytest has no such class
fn passed_request<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    function: FunctionType<'db>,
    roles: RoleReading,
) -> Option<Type<'db>> {
    let class = match roles.role(db, function)? {
        FunctionFrameworkRole::PytestTest => "TopRequest",
        FunctionFrameworkRole::PytestFixture => "SubRequest",
        FunctionFrameworkRole::Composable => return None,
    };
    request_instance(db, env, class)
}

/// whether pytest fills the parameter `name` of `function`, a test or a fixture, from a fixture:
/// it asks the fixtures for it (see [`requested_fixture_names`]) and no `parametrize` mark passes
/// it directly (see [`parametrized_names`])
pub(in crate::types) fn is_fixture_request<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
    name: &Name,
) -> bool {
    requested_fixture_names(db, function).contains(name)
        && !parametrized_names(db, function).may_pass(name)
}

/// whether `function` is a fixture certainly named `name`, so that a request of `name` it makes
/// asks for the fixture it overrides
pub(in crate::types) fn is_own_name<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
    name: &Name,
) -> bool {
    fixtures::fixture_declaration(db, function.definition(db))
        .as_ref()
        .is_some_and(|declaration| declaration.is_named(function.name(db), name))
}

/// a call of a fixture that certainly fails the test that makes it (see [`direct_fixture_call`])
pub(in crate::types) struct DirectFixtureCall<'db> {
    /// the fixture called, of the bindings that may reach the call the first
    fixture: Definition<'db>,
    /// the name pytest certainly finds the fixture under, where it is known
    name: Option<Name>,
}

/// the call at `call` of `callee`, in `scope`, where the name certainly holds a fixture and the
/// call certainly fails the test that runs it: every binding of the name that may reach the call
/// binds what pytest's fixture decorator gives back, which fails with `Failed` whenever it is
/// called, an exception `except Exception` does not catch:
///
/// ```py
/// @pytest.fixture
/// def user() -> str: ...
///
/// def test_user():
///     user()  # Failed: Fixture "user" called directly
/// ```
///
/// the call is made in the body of a test or a fixture pytest runs, wherever that runs on past what
/// comes before it, outside any `try` and any `with`, and the test may not be skipped or expected
/// to fail (see [`fixture_values::fails_where_evaluated`]). a call in a helper, a lambda or a
/// function nested in a test, or at a module's top level, may never run. a binding of a class body
/// is not read, as pytest finds a method fixture through the class, and neither is
/// pytest-asyncio's decorator, which wraps pytest's
pub(in crate::types) fn direct_fixture_call<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
    callee: &ast::ExprName,
    call: TextRange,
) -> Option<DirectFixtureCall<'db>> {
    let ty_python_core::scope::NodeWithScopeKind::Function(function) = scope.node(db) else {
        return None;
    };
    // what reaches the name is asked last: it may ask which bindings of the scope may run, which
    // may infer the very expression the call is in
    let file = scope.program_file(db);
    let module = parsed_module(db, file.python_file(db)).load(db);
    let definition = semantic_index(db, file).expect_single_definition(db, function.node(&module));
    let function = infer_definition_types(db, definition).function_type(definition)?;
    if !collected_role(db, function).is_some_and(FunctionFrameworkRole::is_pytest)
        || !fixture_values::evaluated_whenever_run(db, function, scope, call)
    {
        return None;
    }
    let definitions = marks::reaching_definitions(db, file, callee)?;
    let declaration = |definition: &Definition<'db>| {
        if definition.scope(db).node(db).scope_kind() == ScopeKind::Class {
            return None;
        }
        fixtures::fixture_declaration(db, *definition)
            .as_ref()
            .filter(|declaration| !declaration.is_for_asyncio())
    };
    let first = *definitions.first()?;
    if !definitions
        .iter()
        .all(|definition| declaration(definition).is_some())
        || !fixture_values::fails_where_evaluated(db, function, scope, call)
    {
        return None;
    }
    let name = declaration(&first)
        .and_then(|declaration| declaration.certain_name(&callee.id))
        .cloned();
    Some(DirectFixtureCall {
        fixture: first,
        name,
    })
}

/// the fixtures a fixture request resolves to
#[derive(Debug, Clone, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(in crate::types) enum FixtureLookup<'db> {
    /// the fixtures found, which are equally viable
    Found(Box<[(Definition<'db>, FoundFixture<'db>)]>),
    /// pytest's own `request`, which no fixture declares
    Request,
    /// what pytest passes may not come from a fixture the checker can read, from the source it
    /// names
    Undetermined(Unread<'db>),
    /// no fixture is named so, and nothing else passes the argument
    Missing,
}

/// a source of what pytest passes a function that the checker cannot read, which leaves the value
/// undetermined: the item verification reports it where the parameter's type is not gradual (see
/// the `unverifiable-fixture-type` rule)
#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(in crate::types) enum Unread<'db> {
    /// a class body or a module that may hold a fixture of the name it does not declare in a way
    /// the checker reads: one registered in a loop or through `globals()`, or a value whose type
    /// does not rule out a fixture object
    Fixtures(UnreadScope<'db>),
    /// a plugin of the session that may serve the module: one the checker cannot read, or two
    /// plugins of the name whose order is not known
    Plugins(ProgramFile<'db>),
    /// a `conftest.py` that only some runs load
    Conftest(ProgramFile<'db>),
    /// a mark that may pass the name directly: one of `holder`, the function or class it decorates
    /// or whose body binds it in a `pytestmark`, or of the module's `pytestmark` where `None`,
    /// written in `file`, at `expression` where it is one expression
    Marks {
        holder: Option<Definition<'db>>,
        file: ProgramFile<'db>,
        expression: Option<TextRange>,
    },
    /// a `parametrize` mark of the function whose names are not read
    FunctionMarks(Definition<'db>),
    /// a `parametrize` mark that passes the name values it does not read
    MarkValues,
    /// a `pytest_generate_tests` hook of the scope that may parametrize the name, `None` for a
    /// plugin's
    GenerateTests(Option<UnreadScope<'db>>),
    /// a `mock.patch` of a class collecting a test that inherits the patched method, which may
    /// pass the parameter a mock
    ClassPatch(Definition<'db>),
    /// a class the checker cannot read the type of
    Class(Definition<'db>),
    /// a class the checker does not see that is collected around the node's innermost class,
    /// found through this binding
    UnseenClass(Option<Definition<'db>>),
    /// a `pytest_pycollect_makeitem` hook of a `conftest.py`, or of a plugin where `None`, which
    /// may make the item in pytest's place
    ItemHook(Option<ProgramFile<'db>>),
    /// a `pytest_pyfunc_call` hook of a `conftest.py`, or of a plugin where `None`, that is not a
    /// wrapper, which calls the test in pytest's place with whatever arguments it gives it
    CallHook(Option<ProgramFile<'db>>),
    /// the signature of the test, which is not read
    Signature(Definition<'db>),
    /// the parametrization of the fixture, which is not read: its `params`, or whether it asks
    /// for the fixture it overrides, whose `params` pytest then passes it
    Parametrization(Definition<'db>),
    /// the lookup does not settle what pytest gives: which fixture it gives depends on what was
    /// asked for before, as for a fixture asking for a name while an override of it is set up,
    /// or no one place decides the request, as for a fixture whose tests' nodes disagree
    Unsettled,
}

/// a scope of fixtures or of hooks named by [`Unread`]
#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(in crate::types) enum UnreadScope<'db> {
    Module(ProgramFile<'db>),
    Class(Definition<'db>),
}

/// a fixture a request resolves to
#[derive(Debug, Clone, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(in crate::types) struct FoundFixture<'db> {
    /// the exposures it is found through
    exposures: Vec<fixtures::FixtureExposure<'db>>,
    source: FixtureSource,
    /// the specializations that solve the type variables of what it provides, one for each class
    /// of a node it is found through, which gives the class that declares it its type arguments
    /// (see [`fixtures::inherited_specialization`]). `None` for a fixture found through no class,
    /// or that a class gives no specialization
    specializations: Vec<Option<Specialization<'db>>>,
}

impl<'db> FoundFixture<'db> {
    /// a fixture found in a module or among the plugins, whose value no class specializes
    fn unspecialized(
        exposures: Vec<fixtures::FixtureExposure<'db>>,
        source: FixtureSource,
    ) -> Self {
        Self {
            exposures,
            source,
            specializations: vec![None],
        }
    }

    /// each way the fixture's value is read: its source with each of its specializations
    fn readings(&self) -> impl Iterator<Item = (FixtureSource, Option<Specialization<'db>>)> {
        let source = self.source;
        self.specializations
            .iter()
            .map(move |specialization| (source, *specialization))
    }
}

impl<'db> FixtureLookup<'db> {
    /// the fixtures found in a module or among the plugins, whose values no class specializes
    fn found(fixtures: fixtures::FoundFixtures<'db>, source: FixtureSource) -> Self {
        Self::Found(
            fixtures
                .into_iter()
                .map(|(fixture, exposures)| {
                    (fixture, FoundFixture::unspecialized(exposures, source))
                })
                .collect(),
        )
    }

    /// the fixtures found through `class`, a class of the node a test is collected under, which
    /// specializes the generic classes that declare them
    fn found_in_class(
        db: &'db dyn Db,
        fixtures: fixtures::FoundFixtures<'db>,
        class: Definition<'db>,
    ) -> Self {
        Self::Found(
            fixtures
                .into_iter()
                .map(|(fixture, exposures)| {
                    let specialization = fixtures::inherited_specialization(db, class, fixture);
                    let found = FoundFixture {
                        exposures,
                        source: FixtureSource::Project,
                        specializations: vec![specialization],
                    };
                    (fixture, found)
                })
                .collect(),
        )
    }
}

/// look up the fixture named `name` that `function`, a test or a fixture, requests
///
/// pytest resolves a request from the node it collects a test under (see [`nodes`]), and the
/// requests of every fixture the test uses from that same node. so a test's request resolves to
/// what it does under every node that collects the test, and a fixture's to what it does under every
/// node a test that may use the fixture is collected under (see [`nodes::fixture_nodes`]). where
/// those differ the request resolves to every fixture found: the parameter is given what any of them
/// provides
///
/// a fixture no node sees, a fixture asking for the one it overrides that no node finds it as, and
/// a plugin's fixture asking for the one it overrides are looked up from where they are declared
/// (see [`lookup_from_declaration`])
///
/// the check pass and navigation ask this. a body is typed with what the function's home sees
/// (see [`home_lookup`]), which this checks wherever else pytest collects it
pub(in crate::types) fn lookup_fixture<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
    name: &Name,
) -> &'db FixtureLookup<'db> {
    &fixture_lookup(db, function, name.clone()).lookup
}

/// where pytest collects `function`, a test, with nothing to give it `name`, though the request
/// resolves where it collects it otherwise: pytest fails the test collected there. that is the
/// node's id as pytest spells it, the module's path then the names it finds the classes by, and the
/// binding it finds the innermost class through
pub(in crate::types) fn missing_under<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
    name: &Name,
) -> Option<(String, Option<Definition<'db>>)> {
    let node = fixture_lookup(db, function, name.clone())
        .missing_under
        .as_ref()?;
    node_id(db, node)
}

/// a fixture's request of a fixture of a narrower scope than its own
pub(in crate::types) struct ScopeMismatch<'db> {
    /// the scope of the fixture making the request
    requesting: fixtures::FixtureScope,
    /// each fixture the request may resolve to, with its scope
    requested: Box<[(Definition<'db>, fixtures::FixtureScope)]>,
}

/// the `ScopeMismatch` pytest raises for the request of `name` that `function`, a fixture, makes,
/// where it raises one whenever it sets `function` up
///
/// pytest compares the scope it sets the requesting fixture up with to the scope of the fixture
/// it gives the request (`SubRequest._check_scope`), and refuses one narrower. it sets a fixture up
/// with the scope it is declared with, unless a `parametrize` mark of a test passes the fixture a
/// parameter indirectly, which sets it up with the mark's scope: the one the mark gives, or the
/// narrowest of the fixtures of the names it passes. a scope is read only where it is written as
/// one literal, or has the type of one: a callable decides the scope as pytest registers the
/// fixture. every fixture the request may resolve to (see [`lookup_fixture`]) has to be narrower
pub(in crate::types) fn scope_mismatch<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
    name: &Name,
) -> Option<ScopeMismatch<'db>> {
    if function_framework_role(db, function) != Some(FunctionFrameworkRole::PytestFixture) {
        return None;
    }
    let definition = function.definition(db);
    let requesting = fixtures::fixture_declaration(db, definition)
        .as_ref()?
        .scope()?;
    let FixtureLookup::Found(found) = lookup_fixture(db, function, name) else {
        return None;
    };
    let mut requested = Vec::new();
    for (fixture, _) in found {
        let scope = fixtures::fixture_declaration(db, *fixture)
            .as_ref()?
            .scope()?;
        if scope >= requesting {
            return None;
        }
        requested.push((*fixture, scope));
    }
    if requested.is_empty() || values::request_params(db, definition)?.is_passed_indirectly() {
        return None;
    }
    Some(ScopeMismatch {
        requesting,
        requested: requested.into_boxed_slice(),
    })
}

/// the id pytest spells `node` by, the module's path then the names it finds the classes by, and
/// the binding it finds the innermost class through
fn node_id<'db>(
    db: &'db dyn Db,
    node: &nodes::CollectionNode<'db>,
) -> Option<(String, Option<Definition<'db>>)> {
    node.module.file(db).path(db).as_system_path()?;
    let mut id = relative_path(db, node.module);
    for binding in node.bindings.iter().rev() {
        let symbol = binding.place(db).as_symbol()?;
        id.push_str("::");
        id.push_str(place_table(db, binding.scope(db)).symbol(symbol).name());
    }
    Some((id, node.bindings.first().copied()))
}

/// the path of `module` as pytest spells it in a node's id: relative to the first-party root that
/// holds it, with `/` between its parts, else its file name
fn relative_path(db: &dyn Db, module: ProgramFile<'_>) -> String {
    let Some(path) = module.file(db).path(db).as_system_path() else {
        return module.file(db).path(db).as_str().to_string();
    };
    module
        .program(db)
        .search_paths(db)
        .first_party_roots()
        .find_map(|root| path.strip_prefix(root).ok())
        .map_or_else(
            || path.file_name().unwrap_or_default().to_string(),
            |relative| relative.as_str().replace('\\', "/"),
        )
}

/// what a request resolves to, with a node pytest collects the requesting test under that does
/// not give it the name, when another node does
#[derive(Debug, Clone, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
struct RequestResolution<'db> {
    lookup: FixtureLookup<'db>,
    missing_under: Option<nodes::CollectionNode<'db>>,
}

/// see [`lookup_fixture`]
///
/// looking a fixture's request up may look up what the tests of a node use, which asks what the
/// fixtures they use request in turn. a request that may be anything starts that fixpoint
fn fixture_lookup<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
    name: Name,
) -> &'db RequestResolution<'db> {
    project::assert_outside_home("pytest::fixture_lookup");
    fixture_lookup_query(db, function, name)
}

/// see [`fixture_lookup`]
#[allow(
    clippy::needless_pass_by_value,
    reason = "Salsa requires owned query keys, and lint expectations cannot observe diagnostics from the generated function"
)]
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _, _| RequestResolution {
        lookup: FixtureLookup::Undetermined(Unread::Unsettled),
        missing_under: None,
    },
    heap_size = ruff_memory_usage::heap_size,
)]
fn fixture_lookup_query<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
    name: Name,
) -> RequestResolution<'db> {
    let env = &ProgramEnvironment::from_file(function.program_file(db));
    let name = &name;
    let definition = function.definition(db);
    let role = collected_role(db, function);
    let lookups: Vec<NodeLookup<'db>> = match role {
        Some(FunctionFrameworkRole::PytestTest) => {
            return test_resolution(db, env, function, name, nodes::test_nodes(db, definition))
                .unwrap_or_else(|| RequestResolution {
                    lookup: lookup_from_declaration(db, env, function, name),
                    missing_under: None,
                });
        }
        Some(FunctionFrameworkRole::PytestFixture) => {
            let is_own_name = fixtures::fixture_declaration(db, definition)
                .as_ref()
                .is_some_and(|declaration| declaration.is_named(function.name(db), name));
            // a plugin's fixture is found among the plugins, whose order relative to the project's
            // fixtures is not read here. the body of a fixture of an installed plugin is not
            // checked, and nothing it is given decides what it provides, which is only ever read
            // off its annotation (see `fixture_value_type`)
            if is_own_name && !is_test_file(db, function.program_file(db))
                || is_installed(db, function.program_file(db))
            {
                Vec::new()
            } else {
                nodes::fixture_nodes(db, definition)
                    .iter()
                    .map(|(node, direct)| {
                        let requester = Requester::Fixture(direct);
                        let lookup =
                            lookup_at_node(db, env, node, function, name, &requester, is_own_name);
                        if !is_own_name
                            && asked_while_overriding(db, node, definition, name, &lookup)
                        {
                            NodeLookup::Lookup(FixtureLookup::Undetermined(Unread::Unsettled))
                        } else {
                            lookup
                        }
                    })
                    .collect()
            }
        }
        Some(FunctionFrameworkRole::Composable) | None => Vec::new(),
    };

    let lookup = match combine(lookups) {
        // a plugin's fixture serves every session that registers the plugin, whose tests may give
        // it the name though the project's do not
        Some(FixtureLookup::Missing)
            if role == Some(FunctionFrameworkRole::PytestFixture)
                && (!is_test_file(db, function.program_file(db))
                    || requesters::requesters_may_supply(db, env, function, name)) =>
        {
            FixtureLookup::Undetermined(Unread::Unsettled)
        }
        Some(lookup) => lookup,
        None => lookup_from_declaration(db, env, function, name),
    };
    RequestResolution {
        lookup,
        missing_under: None,
    }
}

/// look up the fixture named `name` that `function`, a test or a fixture, requests, from its home:
/// what its body is typed with
///
/// a test's home is the node it is written under, its module and the classes it is defined in, and
/// a fixture's is the scope it is declared in: a class, a test module or a conftest, which sees the
/// scopes outward from it and the session's plugins. a fixture of a module pytest reads as no scope
/// of its own, such as a helper module whose fixtures test modules import, or of an installed
/// plugin, sees the plugins alone. what pytest gives the function under any other node is checked
/// there, never read here: a request this misses, or cannot decide, leaves the parameter as any
/// unannotated one
///
/// a fixture's request of a name whose fixture at home overrides another, and asks, itself or
/// through what it asks for, for the requesting fixture, is undetermined: pytest steps outward past
/// every fixture of the name already being set up (see [`asked_while_overriding`]), so the request
/// gets one fixture or the other depending on what asked first
///
/// ```py
/// # conftest.py
/// @pytest.fixture
/// def db(): return "conftest"
///
/// # test_db.py
/// @pytest.fixture
/// def helper(db): ...         # the module's `db`, or the conftest's while the module's asks
///
/// @pytest.fixture
/// def db(db, helper): ...
/// ```
pub(in crate::types) fn home_lookup<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
    name: &Name,
) -> &'db FixtureLookup<'db> {
    home_fixture_lookup(db, function, name.clone())
}

/// see [`home_lookup`]
#[allow(
    clippy::needless_pass_by_value,
    reason = "Salsa requires owned query keys, and lint expectations cannot observe diagnostics from the generated function"
)]
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _, _| FixtureLookup::Undetermined(Unread::Unsettled),
    heap_size = ruff_memory_usage::heap_size,
)]
fn home_fixture_lookup<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
    name: Name,
) -> FixtureLookup<'db> {
    let _home = project::HomeComputation::enter("pytest::home_fixture_lookup");
    let definition = function.definition(db);
    let file = definition.program_file(db);
    let env = &ProgramEnvironment::from_file(file);
    let name = &name;
    let node = nodes::home_node(db, definition);
    let no_direct_names = nodes::DirectNames::default();
    let (requester, is_own_name) = match function_framework_role(db, function) {
        Some(FunctionFrameworkRole::PytestTest) => (Requester::Function(function), false),
        Some(FunctionFrameworkRole::PytestFixture) => (
            Requester::Fixture(&no_direct_names),
            is_own_name(db, function, name),
        ),
        Some(FunctionFrameworkRole::Composable) | None => {
            return FixtureLookup::Undetermined(Unread::Unsettled);
        }
    };
    // the scopes the home searches: its module and the conftests above it, where pytest reads
    // the module as a scope of its own
    let modules: Vec<(ProgramFile<'db>, bool)> =
        if is_test_file(db, file) && !is_installed(db, file) {
            std::iter::once((file, true))
                .chain(searched_conftests(db, file).iter().copied())
                .collect()
        } else {
            Vec::new()
        };
    let classes = &*node.classes;
    // an override asks for the fixture it overrides, the next one outward from the scope that
    // gives it under its name
    let (start, mut overrider) = if is_own_name {
        match registered_position(db, classes, &modules, name, definition) {
            Some(position) => (position, Some(Overrider::Nearest(definition))),
            // a fixture of a module that is no scope overrides one of the plugins
            None if modules.is_empty() && classes.is_empty() => {
                (0, Some(Overrider::Nearest(definition)))
            }
            // it is not found under its name at home
            None => return FixtureLookup::Undetermined(Unread::Unsettled),
        }
    } else {
        (0, None)
    };
    if let Some(unread) =
        may_be_supplied_otherwise(db, env, file, classes, &modules, name, &requester)
    {
        return FixtureLookup::Undetermined(unread);
    }
    for class in classes.iter().skip(start) {
        match fixtures::class_fixtures(db, *class, name, overrider) {
            fixtures::ScopeFixtures::Found(fixtures) => {
                let lookup = FixtureLookup::found_in_class(db, fixtures, *class);
                return home_order(db, &node, definition, name, is_own_name, lookup);
            }
            fixtures::ScopeFixtures::Undetermined => {
                return FixtureLookup::Undetermined(Unread::Fixtures(UnreadScope::Class(*class)));
            }
            fixtures::ScopeFixtures::Missing => {}
        }
        overrider = overrider.map(Overrider::passed);
    }
    let skip = start.saturating_sub(classes.len());
    // a module that is no scope of pytest's searches no module, and the session's plugins alone
    let lookup = lookup_in_modules(db, file, &modules[skip..], overrider, name, true);
    home_order(db, &node, definition, name, is_own_name, lookup)
}

/// `lookup`, of a request of `name` that `function` makes at its home `node`, with pytest's request
/// order applied: a fixture asking for another name while a fixture found overrides one of that name
/// and asks for it is undetermined (see [`home_lookup`])
fn home_order<'db>(
    db: &'db dyn Db,
    node: &nodes::CollectionNode<'db>,
    function: Definition<'db>,
    name: &Name,
    is_own_name: bool,
    lookup: FixtureLookup<'db>,
) -> FixtureLookup<'db> {
    let lookup = NodeLookup::Lookup(lookup);
    let is_fixture = fixtures::fixture_declaration(db, function).is_some();
    if is_fixture && !is_own_name && asked_while_overriding(db, node, function, name, &lookup) {
        return FixtureLookup::Undetermined(Unread::Unsettled);
    }
    match lookup {
        NodeLookup::Lookup(lookup) => lookup,
        NodeLookup::Unregistered => FixtureLookup::Undetermined(Unread::Unsettled),
    }
}

/// whether the fixture `fixture` may make its request of `name`, which `lookup` finds for the tests
/// collected under `node`, while a fixture found overrides another of that name and is still being
/// set up: the overriding fixture asks, itself or through the fixtures it asks for, for `fixture`,
/// which pytest then gives the overridden one (see [`chains`])
fn asked_while_overriding<'db>(
    db: &'db dyn Db,
    node: &nodes::CollectionNode<'db>,
    fixture: Definition<'db>,
    name: &Name,
    lookup: &NodeLookup<'db>,
) -> bool {
    let NodeLookup::Lookup(FixtureLookup::Found(found)) = lookup else {
        return false;
    };
    found.iter().any(|(overriding, _)| {
        overridden_fixture(db, node, *overriding, name)
            .is_some_and(|overridden| !matches!(overridden, FixtureLookup::Missing))
            && chains::may_ask_for(db, node, *overriding, fixture)
    })
}

/// what a request of `name` that `function`, a test, makes under each of `nodes` resolves to, each
/// node with whether pytest's default run certainly collects the test under it (see
/// [`lookup_fixture`]). `None` when there is no node
fn test_resolution<'a, 'db: 'a>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    function: FunctionType<'db>,
    name: &Name,
    nodes: impl IntoIterator<Item = &'a (nodes::CollectionNode<'db>, bool)>,
) -> Option<RequestResolution<'db>> {
    let mut missing_under = None;
    // whether a node pytest's default run certainly collects the test under fails it
    let mut fails_certainly = false;
    let lookups: Vec<NodeLookup<'db>> = nodes
        .into_iter()
        .map(|(node, certain)| {
            let lookup = lookup_at_node(
                db,
                env,
                node,
                function,
                name,
                &Requester::Function(function),
                false,
            );
            // a node the test is collected under only maybe types its requests, but never fails
            // them
            if *certain && matches!(lookup, NodeLookup::Lookup(FixtureLookup::Missing)) {
                fails_certainly = true;
                if missing_under.is_none() {
                    missing_under = Some(node.clone());
                }
            }
            lookup
        })
        .collect();
    let lookup = match combine(lookups)? {
        // a test missing the name everywhere it may be collected fails only where it certainly is
        FixtureLookup::Missing if !fails_certainly => {
            FixtureLookup::Undetermined(Unread::Unsettled)
        }
        lookup => lookup,
    };
    // a request missing everywhere is reported as missing
    if matches!(lookup, FixtureLookup::Missing) {
        missing_under = None;
    }
    Some(RequestResolution {
        lookup,
        missing_under,
    })
}

/// what a request resolves to for the tests of one node
enum NodeLookup<'db> {
    Lookup(FixtureLookup<'db>),
    /// the requesting fixture is not found under the name it asks for, so a request of it for the
    /// fixture it overrides is never made for these tests
    Unregistered,
}

/// what asks for a fixture for the tests of a node
enum Requester<'a, 'db> {
    /// the function itself, whose marks pass names directly
    Function(FunctionType<'db>),
    /// a fixture, used by tests whose marks may pass these names directly
    Fixture(&'a nodes::DirectNames),
}

/// the lookups of every node, put together: every fixture any finds, unless one is undetermined.
/// a node whose lookup misses fails its tests before the request is made, so it adds nothing.
/// `None` when no node makes the request
fn combine<'db>(lookups: Vec<NodeLookup<'db>>) -> Option<FixtureLookup<'db>> {
    let mut found: FxIndexMap<Definition<'db>, FoundFixture<'db>> = FxIndexMap::default();
    let mut any = false;
    let mut request = false;
    for lookup in lookups {
        let NodeLookup::Lookup(lookup) = lookup else {
            continue;
        };
        any = true;
        match lookup {
            FixtureLookup::Undetermined(unread) => {
                return Some(FixtureLookup::Undetermined(unread));
            }
            FixtureLookup::Missing => {}
            FixtureLookup::Request => request = true,
            FixtureLookup::Found(more) => {
                for (fixture, more) in more {
                    let found = match found.entry(fixture) {
                        Entry::Vacant(entry) => {
                            entry.insert(more);
                            continue;
                        }
                        Entry::Occupied(entry) => entry.into_mut(),
                    };
                    for exposure in more.exposures {
                        if !found.exposures.contains(&exposure) {
                            found.exposures.push(exposure);
                        }
                    }
                    // the nodes may collect the test under classes that specialize the fixture's
                    // class differently, and the parameter is given what it provides under any
                    for specialization in more.specializations {
                        if !found.specializations.contains(&specialization) {
                            found.specializations.push(specialization);
                        }
                    }
                }
            }
        }
    }
    if !any {
        return None;
    }
    Some(match (found.is_empty(), request) {
        // pytest makes `request` itself, and no fixture may take its name
        (false, true) => FixtureLookup::Undetermined(Unread::Unsettled),
        (false, false) => FixtureLookup::Found(found.into_iter().collect()),
        (true, true) => FixtureLookup::Request,
        (true, false) => FixtureLookup::Missing,
    })
}

/// look up `name` for the tests collected under `node`, as `requester` asks for it (see
/// [`lookup_in_scopes`])
///
/// `is_own_name` says the requester is a fixture asking for the name it declares, which it is found
/// under for the tests of every node that uses it under that name
fn lookup_at_node<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    node: &nodes::CollectionNode<'db>,
    function: FunctionType<'db>,
    name: &Name,
    requester: &Requester<'_, 'db>,
    is_own_name: bool,
) -> NodeLookup<'db> {
    // a class that is not seen may give the tests any fixture
    if node.open {
        return NodeLookup::Lookup(FixtureLookup::Undetermined(Unread::UnseenClass(
            node.bindings.first().copied(),
        )));
    }
    let classes = &*node.classes;
    let definition = function.definition(db);
    let modules: Vec<(ProgramFile<'db>, bool)> = std::iter::once((node.module, true))
        .chain(searched_conftests(db, node.module).iter().copied())
        .collect();
    // a fixture that asks for another name asks for it afresh, as a test would. one asking for
    // the name it is found under asks for the fixture found under it before itself: the scope
    // that gives the requester may give another one too, which the lookup finds once it leaves the
    // requester out
    let (start, overrider) = if is_own_name {
        match registered_position(db, classes, &modules, name, definition) {
            Some(position) => (position, Some(Overrider::Nearest(definition))),
            None => return NodeLookup::Unregistered,
        }
    } else {
        (0, None)
    };
    NodeLookup::Lookup(lookup_in_scopes(
        db,
        env,
        node.module,
        classes,
        &modules,
        start,
        overrider,
        name,
        Some(requester),
    ))
}

/// what the fixture `fixture`, found by `name` for the tests collected under `node`, finds when it
/// asks for the name itself: the fixture it overrides. a fixture the node's classes and modules hold
/// only under other names overrides nothing, and asks for the name as any other fixture does:
///
/// ```py
/// @pytest.fixture
/// def client(client): ...  # given what `conftest.py` calls `client`
///
/// wrapped = client
/// del client
/// ```
///
/// one they do not hold at all is a plugin's, behind which only other plugins' are found: none
/// where no other plugin provides one, and `None` otherwise, as their order among the plugins is
/// not read
fn overridden_fixture<'db>(
    db: &'db dyn Db,
    node: &nodes::CollectionNode<'db>,
    fixture: Definition<'db>,
    name: &Name,
) -> Option<FixtureLookup<'db>> {
    let modules: Vec<(ProgramFile<'db>, bool)> = std::iter::once((node.module, true))
        .chain(searched_conftests(db, node.module).iter().copied())
        .collect();
    let registered = registered_position(db, &node.classes, &modules, name, fixture);
    let Some((position, overrider)) = registered
        .map(|position| (position, Some(Overrider::Nearest(fixture))))
        .or_else(|| {
            search_scopes(db, &node.classes, &modules)
                .flatten()
                .any(|scope| fixtures::holds(db, scope, fixture))
                .then_some((0, None))
        })
    else {
        return matches!(
            fixtures::plugin_fixtures(db, node.module, name, Some(fixture)),
            fixtures::PluginFixtures::Missing
        )
        .then_some(FixtureLookup::Missing);
    };
    Some(lookup_in_scopes(
        db,
        &ProgramEnvironment::from_file(node.module),
        node.module,
        &node.classes,
        &modules,
        position,
        overrider,
        name,
        None,
    ))
}

/// what the fixture `fixture`, which the module `module` gives under `name`, finds when it asks
/// for the name itself, for the tests of a module below it: the fixture it overrides, `None` where
/// the module gives no fixture of the name
fn overridden_in_module<'db>(
    db: &'db dyn Db,
    module: ProgramFile<'db>,
    fixture: Definition<'db>,
    name: &Name,
) -> Option<FixtureLookup<'db>> {
    let modules: Vec<(ProgramFile<'db>, bool)> = std::iter::once((module, true))
        .chain(searched_conftests(db, module).iter().copied())
        .collect();
    let position = registered_position(db, &[], &modules, name, fixture)?;
    Some(lookup_in_scopes(
        db,
        &ProgramEnvironment::from_file(module),
        module,
        &[],
        &modules,
        position,
        Some(Overrider::Nearest(fixture)),
        name,
        None,
    ))
}

/// what the check pass's replay of an item finds for a request of a name from a node (see
/// [`replayed_lookup`])
#[derive(Debug, Clone)]
struct ReplayedLookup<'db> {
    /// what the scopes past every binding of a dynamic value give
    lookup: FixtureLookup<'db>,
    /// the first binding of a dynamic value passed over, which may hold a fixture of the name
    dynamic: Option<Definition<'db>>,
}

/// look up `name` for the tests collected under `node`, as pytest finds it for an item, from the
/// scope at `start`, with `overrider`, the fixture asking for the one it overrides, left out (see [`lookup_in_scopes`])
///
/// a scope that may hold a fixture of the name only through a binding whose value has a dynamic
/// type, as one `json.loads` gives, or `pytest.importorskip` of a module that doesn't resolve, is a
/// source that is read: where the value is a fixture of the name it provides a value of a dynamic
/// type, and where it is not, the scopes further out give the name. so the lookup passes over it,
/// and the replay passes what those scopes give beside a dynamic value
///
/// ```py
/// # conftest.py
/// @pytest.fixture
/// def db(): return "a string"
///
/// # test_a.py
/// db = json.loads("{}").get("db")   # a fixture, or not
///
/// def test_it(db: int): ...          # passed `str` where `db` is not a fixture
/// ```
fn replayed_lookup<'db>(
    db: &'db dyn Db,
    node: &nodes::CollectionNode<'db>,
    mut start: usize,
    mut overrider: Option<Overrider<'db>>,
    name: &Name,
) -> ReplayedLookup<'db> {
    let env = ProgramEnvironment::from_file(node.module);
    let modules: Vec<(ProgramFile<'db>, bool)> = std::iter::once((node.module, true))
        .chain(searched_conftests(db, node.module).iter().copied())
        .collect();
    let mut dynamic = None;
    loop {
        let lookup = lookup_in_scopes(
            db,
            &env,
            node.module,
            &node.classes,
            &modules,
            start,
            overrider,
            name,
            None,
        );
        if let FixtureLookup::Undetermined(Unread::Fixtures(scope)) = &lookup
            && let Some(position) = scope_position(&node.classes, &modules, *scope)
            && position >= start
            && let Some(binding) = dynamic_fixture_binding(db, *scope, name)
        {
            dynamic.get_or_insert(binding);
            start = position + 1;
            overrider = overrider.map(Overrider::passed);
            continue;
        }
        return ReplayedLookup { lookup, dynamic };
    }
}

/// what the fixture `fixture`, found by `name` for the tests collected under `node`, finds when it
/// asks for the name itself in the replay of an item (see [`replayed_lookup`]): the fixture it
/// overrides. a fixture none of the node's scopes gives is a plugin's, behind which are the
/// fixtures of the plugins registered before it (see [`fixtures::plugin_fixtures_behind`])
///
/// `is_asking_again` says that `fixture` was found before on the way to this request, so a further
/// registration of it asks. the outermost is taken for it, which every one after that is behind
fn replayed_override<'db>(
    db: &'db dyn Db,
    node: &nodes::CollectionNode<'db>,
    fixture: Definition<'db>,
    name: &Name,
    is_asking_again: bool,
) -> ReplayedLookup<'db> {
    let modules: Vec<(ProgramFile<'db>, bool)> = std::iter::once((node.module, true))
        .chain(searched_conftests(db, node.module).iter().copied())
        .collect();
    let mut positions = registered_positions(db, &node.classes, &modules, name, fixture);
    let asking = if is_asking_again {
        positions
            .last()
            .map(|position| (position, Overrider::Outermost(fixture)))
    } else {
        positions
            .next()
            .map(|position| (position, Overrider::Nearest(fixture)))
    };
    let is_held = || {
        search_scopes(db, &node.classes, &modules)
            .flatten()
            .any(|scope| fixtures::holds(db, scope, fixture))
    };
    let Some((position, overrider)) = asking
        .map(|(position, overrider)| (position, Some(overrider)))
        // one asking again asks further out than it did, which ends the walk
        .or_else(|| (!is_asking_again && is_held()).then_some((0, None)))
    else {
        let behind = fixtures::plugin_fixtures_behind(db, node.module, name, fixture);
        return ReplayedLookup {
            lookup: plugin_lookup(db, node.module, behind),
            dynamic: None,
        };
    };
    replayed_lookup(db, node, position, overrider, name)
}

/// the position of `scope` among `classes` then `modules`, as [`lookup_in_scopes`] counts them
fn scope_position<'db>(
    classes: &[Definition<'db>],
    modules: &[(ProgramFile<'db>, bool)],
    scope: UnreadScope<'db>,
) -> Option<usize> {
    match scope {
        UnreadScope::Class(class) => classes.iter().position(|searched| *searched == class),
        UnreadScope::Module(module) => modules
            .iter()
            .position(|(searched, _)| *searched == module)
            .map(|position| classes.len() + position),
    }
}

/// the first binding through which `scope` may hold a fixture of `name` the checker does not
/// read, where every such binding holds a value of a dynamic type and nothing else of the scope is
/// unread (see [`fixtures::unread_fixture_source`])
fn dynamic_fixture_binding<'db>(
    db: &'db dyn Db,
    scope: UnreadScope<'db>,
    name: &Name,
) -> Option<Definition<'db>> {
    let search_scope = match scope {
        UnreadScope::Module(module) => {
            fixtures::FixtureSearchScope::Scope(global_scope(db, module))
        }
        UnreadScope::Class(class) => {
            fixtures::FixtureSearchScope::Class(original_class_type(db, class)?)
        }
    };
    let source = fixtures::unread_fixture_source(db, search_scope, name);
    if source.dynamic { source.binding } else { None }
}

/// the position, among the classes then the modules a lookup searches, of the nearest scope that
/// registers `fixture` under `name`
fn registered_position<'db>(
    db: &'db dyn Db,
    classes: &[Definition<'db>],
    modules: &[(ProgramFile<'db>, bool)],
    name: &Name,
    fixture: Definition<'db>,
) -> Option<usize> {
    registered_positions(db, classes, modules, name, fixture).next()
}

/// the positions, among the classes then the modules a lookup searches, of the scopes that register
/// `fixture` under `name`, nearest first
fn registered_positions<'db>(
    db: &'db dyn Db,
    classes: &[Definition<'db>],
    modules: &[(ProgramFile<'db>, bool)],
    name: &Name,
    fixture: Definition<'db>,
) -> impl Iterator<Item = usize> {
    search_scopes(db, classes, modules)
        .enumerate()
        .filter(move |(_, scope)| {
            scope.is_some_and(|scope| fixtures::registers(db, scope, name, fixture))
        })
        .map(|(position, _)| position)
}

/// the scopes a lookup among `classes` then `modules` searches in turn, `None` for a class that is
/// not read
fn search_scopes<'db>(
    db: &'db dyn Db,
    classes: &[Definition<'db>],
    modules: &[(ProgramFile<'db>, bool)],
) -> impl Iterator<Item = Option<fixtures::FixtureSearchScope<'db>>> {
    let class_scopes = classes
        .iter()
        .map(|class| original_class_type(db, *class).map(fixtures::FixtureSearchScope::Class));
    let module_scopes = modules.iter().map(|(module, _)| {
        Some(fixtures::FixtureSearchScope::Scope(global_scope(
            db, *module,
        )))
    });
    class_scopes.chain(module_scopes)
}

/// look up `name` from where `function` is declared, the node its tests would be collected under
/// were it a test
fn lookup_from_declaration<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    function: FunctionType<'db>,
    name: &Name,
) -> FixtureLookup<'db> {
    let definition = function.definition(db);
    let file = env.program_file_of(db, function.file(db));
    let classes: Vec<Definition<'db>> = fixtures::enclosing_classes(db, definition).collect();
    let modules: Vec<(ProgramFile<'db>, bool)> = std::iter::once((file, true))
        .chain(searched_conftests(db, file).iter().copied())
        .collect();
    let is_fixture =
        function_framework_role(db, function) == Some(FunctionFrameworkRole::PytestFixture);
    let lookup = lookup_in_scopes(
        db,
        env,
        file,
        &classes,
        &modules,
        0,
        is_fixture.then_some(Overrider::Nearest(definition)),
        name,
        Some(&Requester::Function(function)),
    );
    match lookup {
        // a fixture's requests resolve against the test that asks for it, which may give it what
        // the fixture's own module and conftests do not
        FixtureLookup::Missing
            if is_fixture && requesters::requesters_may_supply(db, env, function, name) =>
        {
            FixtureLookup::Undetermined(Unread::Unsettled)
        }
        lookup => lookup,
    }
}

/// look up `name` in pytest's shadowing order: the classes a test is collected under (innermost
/// first, each through its hierarchy), the module it is collected from, then the `conftest.py`
/// files that apply to it (nearest first), then the plugins registered for the session (see
/// `plugins`). the first hit wins. `modules` holds the module and the conftests, each with whether
/// every session that may run the test loads it, and the search starts from the scope at `start`.
/// `overrider`, the fixture asking for the one it overrides, never fulfils its own request
///
/// an argument that something other than a fixture may pass for `requester`, such as a hook's
/// direct parametrization, shadows every fixture of its name: pytest gives such a name a fixture
/// definition of its own, which it finds before any other. without a requester only the fixtures
/// are looked up
#[expect(clippy::too_many_arguments)]
fn lookup_in_scopes<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    module: ProgramFile<'db>,
    classes: &[Definition<'db>],
    modules: &[(ProgramFile<'db>, bool)],
    start: usize,
    mut overrider: Option<Overrider<'db>>,
    name: &Name,
    requester: Option<&Requester<'_, 'db>>,
) -> FixtureLookup<'db> {
    if let Some(requester) = requester
        && let Some(unread) =
            may_be_supplied_otherwise(db, env, module, classes, modules, name, requester)
    {
        return FixtureLookup::Undetermined(unread);
    }

    if start == 0 && overrider.is_none() {
        return lookup_in_classes_then_modules(db, module, classes, name);
    }
    for class in classes.iter().skip(start) {
        match fixtures::class_fixtures(db, *class, name, overrider) {
            fixtures::ScopeFixtures::Found(fixtures) => {
                return FixtureLookup::found_in_class(db, fixtures, *class);
            }
            fixtures::ScopeFixtures::Undetermined => {
                return FixtureLookup::Undetermined(Unread::Fixtures(UnreadScope::Class(*class)));
            }
            fixtures::ScopeFixtures::Missing => {}
        }
        overrider = overrider.map(Overrider::passed);
    }
    let skip = start.saturating_sub(classes.len());
    lookup_in_module_chain(db, module, &modules[skip..], overrider, name)
}

/// look up `name` for a test collected from `module` under `classes`, from the first scope, with
/// no fixture left out (see [`lookup_in_scopes`])
fn lookup_in_classes_then_modules<'db>(
    db: &'db dyn Db,
    module: ProgramFile<'db>,
    classes: &[Definition<'db>],
    name: &Name,
) -> FixtureLookup<'db> {
    for class in classes {
        match fixtures::class_fixtures(db, *class, name, None) {
            fixtures::ScopeFixtures::Found(fixtures) => {
                return FixtureLookup::found_in_class(db, fixtures, *class);
            }
            fixtures::ScopeFixtures::Undetermined => {
                return FixtureLookup::Undetermined(Unread::Fixtures(UnreadScope::Class(*class)));
            }
            fixtures::ScopeFixtures::Missing => {}
        }
    }
    module_chain_fixtures(db, module, name.clone()).clone()
}

/// look up `name` among the fixtures of the modules a test of `module` sees, its own and its
/// conftests', then among the plugins (see [`lookup_in_scopes`]), for a request no fixture of a
/// class it is collected under answers
#[allow(
    clippy::needless_pass_by_value,
    reason = "Salsa requires owned query keys, and lint expectations cannot observe diagnostics from the generated function"
)]
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _, _| FixtureLookup::Undetermined(Unread::Unsettled),
    heap_size = ruff_memory_usage::heap_size,
)]
fn module_chain_fixtures<'db>(
    db: &'db dyn Db,
    module: ProgramFile<'db>,
    name: Name,
) -> FixtureLookup<'db> {
    let _home = project::HomeComputation::enter("pytest::module_chain_fixtures");
    let modules: Vec<(ProgramFile<'db>, bool)> = std::iter::once((module, true))
        .chain(searched_conftests(db, module).iter().copied())
        .collect();
    lookup_in_module_chain(db, module, &modules, None, &name)
}

/// look up `name` among the fixtures of `modules`, then among the plugins of `module`'s session
fn lookup_in_module_chain<'db>(
    db: &'db dyn Db,
    module: ProgramFile<'db>,
    modules: &[(ProgramFile<'db>, bool)],
    overrider: Option<Overrider<'db>>,
    name: &Name,
) -> FixtureLookup<'db> {
    // which session a module of fixtures that is neither a test module nor a `conftest.py` is
    // part of depends on what names it as a plugin
    lookup_in_modules(
        db,
        module,
        modules,
        overrider,
        name,
        is_test_file(db, module),
    )
}

/// look up `name` among the fixtures of `modules`, then, where `reads_plugins` says, among the
/// plugins of `module`'s session
fn lookup_in_modules<'db>(
    db: &'db dyn Db,
    module: ProgramFile<'db>,
    modules: &[(ProgramFile<'db>, bool)],
    mut overrider: Option<Overrider<'db>>,
    name: &Name,
    reads_plugins: bool,
) -> FixtureLookup<'db> {
    // the nearest module that may bind the name to a fixture the checker does not read
    let mut may_be_bound_otherwise = None;
    for (scope, loaded_by_every_session) in modules.iter().copied() {
        // an override asks for the fixture it overrides, which `module_fixtures` never answers
        // with the requester itself
        match fixtures::module_fixtures(db, scope, name, overrider) {
            fixtures::ScopeFixtures::Found(fixtures) => {
                if let Some(unread) = may_be_bound_otherwise {
                    return FixtureLookup::Undetermined(unread);
                }
                if !loaded_by_every_session {
                    return FixtureLookup::Undetermined(Unread::Conftest(scope));
                }
                return FixtureLookup::found(fixtures, FixtureSource::Project);
            }
            fixtures::ScopeFixtures::Undetermined => {
                may_be_bound_otherwise.get_or_insert(Unread::Fixtures(UnreadScope::Module(scope)));
            }
            fixtures::ScopeFixtures::Missing => {}
        }
        overrider = overrider.map(Overrider::passed);
    }

    if name == "request" {
        return FixtureLookup::Request;
    }

    if let Some(unread) = may_be_bound_otherwise {
        return FixtureLookup::Undetermined(unread);
    }
    if !reads_plugins {
        return FixtureLookup::Undetermined(Unread::Plugins(module));
    }

    plugin_lookup(
        db,
        module,
        fixtures::plugin_fixtures(db, module, name, overrider.map(Overrider::fixture)),
    )
}

/// the lookup `plugins`, the plugin fixtures of `module`'s session, answer
fn plugin_lookup<'db>(
    db: &'db dyn Db,
    module: ProgramFile<'db>,
    plugins: fixtures::PluginFixtures<'db>,
) -> FixtureLookup<'db> {
    match plugins {
        // several are found where the bindings of a module's `pytest_plugins` it may end with
        // register different plugins, so the parameter receives the value of any one of them
        fixtures::PluginFixtures::Found(fixtures) => FixtureLookup::Found(
            fixtures
                .into_iter()
                .map(|(fixture, exposures)| {
                    let source = FixtureSource::of_plugin_fixture(db, fixture);
                    (fixture, FoundFixture::unspecialized(exposures, source))
                })
                .collect(),
        ),
        fixtures::PluginFixtures::Missing => FixtureLookup::Missing,
        fixtures::PluginFixtures::Undetermined(plugin) => {
            let scope = match plugin {
                Some(plugins::PluginScope::Module(plugin)) => Some(UnreadScope::Module(plugin)),
                Some(plugins::PluginScope::Class(class)) => class
                    .as_static()
                    .map(|class| UnreadScope::Class(class.definition(db))),
                None => None,
            };
            FixtureLookup::Undetermined(scope.map_or(Unread::Plugins(module), Unread::Fixtures))
        }
    }
}

/// what other than a fixture may pass the argument `name` for the tests collected from `module`
/// under `classes`, if anything may: a `pytest_generate_tests` hook of the module, of a
/// `conftest.py` that applies to it, of a plugin or of the innermost class, or a mark or class
/// decorator (see [`marks_may_supply`])
fn may_be_supplied_otherwise<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    module: ProgramFile<'db>,
    classes: &[Definition<'db>],
    modules: &[(ProgramFile<'db>, bool)],
    name: &Name,
    requester: &Requester<'_, 'db>,
) -> Option<Unread<'db>> {
    if let Some((generating, _)) = modules.iter().find(|(module, _)| {
        generated::module_generated_arguments(db, *module)
            .as_ref()
            .is_some_and(|arguments| arguments.may_supply(name))
    }) {
        return Some(Unread::GenerateTests(Some(UnreadScope::Module(
            *generating,
        ))));
    }
    if plugins::session_plugins(db, module)
        .iter()
        .any(|session| session.generates(name))
    {
        return Some(Unread::GenerateTests(None));
    }
    if let Some(class) = classes.first() {
        match original_class_type(db, *class) {
            None => return Some(Unread::Class(*class)),
            Some(class_type) => {
                if generated::class_generated_arguments(db, class_type)
                    .is_some_and(|arguments| arguments.may_supply(name))
                {
                    return Some(Unread::GenerateTests(Some(UnreadScope::Class(*class))));
                }
            }
        }
    }
    match requester {
        Requester::Function(function) => {
            if has_unreadable_parametrize(db, env, *function) {
                return Some(Unread::FunctionMarks(function.definition(db)));
            }
            if let Some(patching) = inherited_class_patch(db, env, classes, *function, name) {
                return Some(Unread::ClassPatch(patching));
            }
        }
        Requester::Fixture(direct) => {
            if direct.may_pass(name) {
                return Some(Unread::MarkValues);
            }
        }
    }
    marks_may_supply(db, module, classes, name).then(|| Unread::Marks {
        holder: classes.first().copied(),
        file: classes
            .first()
            .map_or(module, |class| class.program_file(db)),
        expression: None,
    })
}

/// the class whose `mock.patch`, deriving from the one that defines `function`, may pass the test
/// collected under `classes`, innermost first, the argument of its parameter `name`: the patched
/// class, or the innermost of `classes` where its bases are not read
///
/// a class-level patch patches each `test*` attribute `dir()` finds on the class, so the methods it
/// inherits too, which take its mocks ahead of pytest's arguments, and pytest leaves as many names
/// out of the ones it asks the fixtures for (`getfuncargnames`). those of the class that defines
/// the method are counted where its signature is read (see [`arguments::fixture_argument_names`]),
/// and a base's patches never reach it, but a subclass's may, and then any of its names may be
/// left out
///
/// ```py
/// class Base:
///     def test_it(self, mocked): ...    # `mocked` is the mock under `TestPatched`
///
/// @mock.patch("os.getcwd")
/// class TestPatched(Base): ...
/// ```
fn inherited_class_patch<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    classes: &[Definition<'db>],
    function: FunctionType<'db>,
    name: &Name,
) -> Option<Definition<'db>> {
    let collecting = *classes.first()?;
    let definition = function.definition(db);
    let index = semantic_index(db, definition.program_file(db));
    let defining = index
        .scope(definition.file_scope(db))
        .node()
        .as_class()
        .map(|class| index.expect_single_definition(db, class));
    let module = parsed_module(db, function.python_file(db)).load(db);
    let parameters = &function.node(db, function.file(db), &module).parameters;
    // the mocks are passed by position
    if !parameters
        .posonlyargs
        .iter()
        .chain(&parameters.args)
        .any(|parameter| parameter.parameter.name.id == *name)
    {
        return None;
    }
    let Some(class) = original_class_type(db, collecting) else {
        return Some(collecting);
    };
    for base in class.iter_mro(db) {
        let base = match base {
            ClassBase::Class(base) => match base.static_class_literal(db) {
                Some(base) => base.definition(db),
                None => return Some(collecting),
            },
            ClassBase::Protocol | ClassBase::Generic | ClassBase::TypedDict(_) => continue,
            ClassBase::Any | ClassBase::Dynamic(_) | ClassBase::Divergent(_) => {
                return Some(collecting);
            }
        };
        if Some(base) == defining {
            return None;
        }
        let DefinitionKind::Class(class_ref) = base.kind(db) else {
            continue;
        };
        let parsed = parsed_module(db, base.python_file(db)).load(db);
        if class_ref
            .node(&parsed)
            .decorator_list
            .iter()
            .any(|decorator| {
                !matches!(
                    arguments::class_mock_patch(db, env, base, decorator),
                    arguments::MockPatch::NotAPatch | arguments::MockPatch::Passes(0)
                )
            })
        {
            return Some(base);
        }
    }
    None
}

/// where a fixture is declared, which decides what its type is read from
#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(in crate::types) enum FixtureSource {
    /// the project's own code, whose fixture bodies are read for a type they do not annotate: a
    /// class, a test module or a `conftest.py`, or a module of the project a session registers as
    /// a plugin, as a `conftest.py`'s `pytest_plugins` does
    Project,
    /// a plugin installed in the environment, which is third-party code, so nothing is recovered
    /// from a fixture's body
    InstalledPlugin,
}

impl FixtureSource {
    /// the source of `fixture`, which a plugin of the session provides, by where it is declared:
    /// a plugin of the project may expose a fixture an installed module declares, by importing it
    fn of_plugin_fixture(db: &dyn Db, fixture: Definition<'_>) -> Self {
        if is_installed(db, fixture.program_file(db)) {
            FixtureSource::InstalledPlugin
        } else {
            FixtureSource::Project
        }
    }
}

/// the type a parameter bound to the fixture `definition` declares receives, or `None` when it
/// cannot be derived: an installed plugin's fixture without a return type, a gradual return, a
/// `staticmethod` or `classmethod` below the fixture's decorator and another decorator, an
/// asynchronous fixture no plugin is known to await, or a fixture that provides `Never`.
/// `request_file` holds the function requesting it, whose session decides that.
/// `class_specialization` solves the type variables of the class the fixture is a method of, as a
/// subclass inheriting `Base[int]` does; without one they are unsolved
///
/// pytest calls the fixture's function and passes on what it returns, or for a generator function,
/// what it first yields. a coroutine function or an asynchronous generator function provides what
/// pytest-asyncio or anyio awaits from it, when that is all a test may be passed (see
/// [`awaited_by_plugin`]). a decorator below the fixture's changes what pytest calls (see
/// [`decorated_fixture_signature`]), and the fixture provides what calling that gives, unless it
/// may be a generator, a coroutine or an asynchronous generator, which pytest would have driven or
/// left to a plugin had what it calls been a generator or coroutine function
///
/// a `pytest_fixture_setup` hook of a `conftest.py` or a plugin, a wrapper or not, leaves this as
/// it is: pytest passes the test the value its own implementation of the hook caches on the
/// fixture's definition, not the hook's result, so another implementation changes the value only
/// by writing that state, which is outside what the checker reads
///
/// ```py
/// # conftest.py
/// def pytest_fixture_setup(fixturedef, request):
///     print(fixturedef.argname)         # returns `None`, so pytest's own implementation runs
/// ```
fn fixture_value_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    request_file: ProgramFile<'db>,
    definition: Definition<'db>,
    source: FixtureSource,
    class_specialization: Option<Specialization<'db>>,
) -> Option<Type<'db>> {
    let (called, signature) = match fixtures::fixture_function(db, definition) {
        Some(function) => (
            CalledFixture::Function(function),
            function.signature(db).iter().last()?,
        ),
        None => (
            CalledFixture::Decorated,
            decorated_fixture_signature(db, env, definition, source)?,
        ),
    };
    // an `async def` that does not yield returns a coroutine of what its annotation says
    let returned = signature.return_ty;
    let (provided, unannotated) = match called {
        CalledFixture::Function(function) => {
            let module = parsed_module(db, function.python_file(db)).load(db);
            let node = function.node(db, function.file(db), &module);
            if matches!(source, FixtureSource::InstalledPlugin) && node.returns.is_none() {
                return None;
            }
            let index = semantic_index(db, function.definition(db).program_file(db));
            let is_generator = index
                .node_scope(NodeWithScopeRef::Function(node))
                .is_generator_function(index);
            if node.is_async && !awaited_by_plugin(db, request_file, definition) {
                return None;
            }
            let provided = match (node.is_async, is_generator) {
                (false, false) => Some(returned),
                (false, true) => first_type_argument(
                    db,
                    env,
                    returned,
                    // `GeneratorType` is what a generator function without an annotation returns
                    &[
                        KnownClass::GeneratorType,
                        KnownClass::Generator,
                        KnownClass::Iterator,
                        KnownClass::Iterable,
                    ],
                ),
                (true, false) => returned
                    .known_specialization(db, env, KnownClass::CoroutineType)
                    .and_then(|coroutine| coroutine.types(db).get(2).copied()),
                (true, true) => first_type_argument(
                    db,
                    env,
                    returned,
                    &[
                        KnownClass::AsyncGeneratorType,
                        KnownClass::AsyncGenerator,
                        KnownClass::AsyncIterator,
                    ],
                ),
            }?;
            (provided, node.returns.is_none().then_some(function))
        }
        CalledFixture::Decorated => {
            // what a decorator's result is at runtime is not what its type says: a decorator
            // typed `(F) -> F` returns a wrapper `def` typed as the function it was given, and a
            // `functools.wraps` wrapper or a `functools.partial` is typed as an instance but is,
            // or unwraps to, a function. so whether pytest finds a generator or coroutine function
            // behind it is not known, and a result that may be the generator or coroutine pytest
            // would have driven or awaited leaves the fixture untyped. whatever it is, an `object`
            // is what it gives
            let may_unwrap = !returned.is_object()
                && [
                    KnownClass::CoroutineType,
                    KnownClass::GeneratorType,
                    KnownClass::AsyncGeneratorType,
                ]
                .into_iter()
                .any(|class| {
                    class
                        .to_instance_unknown(db, env)
                        .is_assignable_to(db, env, returned)
                });
            if may_unwrap {
                return None;
            }
            (returned, None)
        }
    };
    let provided = provided.apply_optional_specialization(db, class_specialization);
    // nothing solves the fixture's own type variables when pytest calls it, nor those of a class
    // it is a method of that `class_specialization` leaves
    let provided = match signature.generic_context {
        Some(context) => {
            provided.apply_specialization(db, context.unknown_specialization(db, None))
        }
        None => provided,
    };
    // an unannotated fixture provides what an undeclared attribute assigned its value declares,
    // read as a test reads an attribute whose class may hold another: `return "eu"` provides
    // `str`, as an override of the fixture or a mark parametrizing its name may pass the test
    // another string. a written return type is what it says
    let provided = if let Some(function) = unannotated {
        implicit_attribute_type(db, env, function.file(db), provided)
            .promote_class_literals(db, env)
    } else {
        provided
    };
    // a fixture that never returns, as a base fixture raising `NotImplementedError` for every
    // directory to override does, gives the test that sets it up no value: what reaches a
    // parameter of it comes from the overrides
    (!provided.is_dynamic() && !provided.is_never() && !provided.has_typevar(db, env))
        .then_some(provided)
}

/// what pytest calls to set a fixture up, as far as what it passes the test depends on it
enum CalledFixture<'db> {
    /// the fixture's own function, which pytest asks whether it is a generator or coroutine
    /// function
    Function(FunctionType<'db>),
    /// what decorators below the fixture's give, whose function is not known from its type
    Decorated,
}

/// the signature pytest calls the fixture `definition` declares through where decorators below the
/// fixture's stand between it and its function: that of what applying the decorators to the
/// function gives (see [`fixtures::decorated_fixture_callable`]), or `None` where it has more than
/// one
///
/// ```py
/// @pytest.fixture
/// @contextmanager
/// def connection() -> Iterator[str]:  # provides a `_GeneratorContextManager[str]`
///     yield "connected"
/// ```
fn decorated_fixture_signature<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    definition: Definition<'db>,
    source: FixtureSource,
) -> Option<&'db Signature<'db>> {
    let callable =
        fixtures::decorated_fixture_callable(db, env, definition, source)?.resolve_type_alias(db);
    if let Type::FunctionLiteral(function) = callable {
        return function.signature(db).iter().last();
    }
    let callables = callable.try_upcast_to_callable(db, env)?;
    let mut signatures = callables.signatures(db);
    let signature = signatures.next()?;
    if signatures.next().is_some() {
        return None;
    }
    Some(signature)
}

/// the first type argument of `ty` as an instance of one of `classes`: what a generator annotated
/// with it yields
fn first_type_argument<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
    classes: &[KnownClass],
) -> Option<Type<'db>> {
    classes.iter().find_map(|class| {
        ty.known_specialization(db, env, *class)
            .and_then(|specialization| specialization.types(db).first().copied())
    })
}

/// whether whatever a function of `request_file` is passed for the asynchronous fixture
/// `definition` declares is what a plugin awaits from the fixture, in every session that may run
/// that function
///
/// pytest-asyncio awaits the fixtures its mode says for every test, and anyio's plugin any fixture
/// for a test whose fixtures hold `anyio_backend`. a fixture neither awaits for a test is set up by
/// pytest's own hook. pytest 9 refuses it there, failing the test, so a fixture some plugin may
/// await passes nothing else. an earlier pytest passes the test the coroutine or asynchronous
/// generator itself, so under it only a fixture pytest-asyncio awaits for every test is known to
/// pass what it awaits. a fixture no plugin may await passes nothing under pytest 9, and is left
/// unknown as one that provides `Never` is
///
/// in a session with a plugin the checker cannot read, which fixtures are awaited is not known
/// (see [`plugins::SessionPlugins::awaited_fixtures`])
fn awaited_by_plugin<'db>(
    db: &'db dyn Db,
    request_file: ProgramFile<'db>,
    definition: Definition<'db>,
) -> bool {
    let for_asyncio = fixtures::fixture_declaration(db, definition)
        .as_ref()
        .is_some_and(fixtures::FixtureDeclaration::is_for_asyncio);
    let refuses_unawaited = fixtures::installed_pytest_version(db, request_file.program(db))
        .is_some_and(|version| version.is_at_least(9, 0));
    let mut always = true;
    let mut sometimes = false;
    for session in plugins::session_plugins(db, request_file) {
        let plugins::AwaitedFixtures::Known {
            always: always_awaited,
            sometimes: sometimes_awaited,
        } = session.awaited_fixtures()
        else {
            return false;
        };
        always &= always_awaited.includes(for_asyncio);
        sometimes |= sometimes_awaited.includes(for_asyncio);
    }
    always || (refuses_unawaited && sometimes)
}

/// whether a decorator of `function` is a `parametrize` mark whose names cannot be read
fn has_unreadable_parametrize<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    function: FunctionType<'db>,
) -> bool {
    let definition = function.definition(db);
    let module = parsed_module(db, function.python_file(db)).load(db);
    function
        .node(db, function.file(db), &module)
        .decorator_list
        .iter()
        .any(|decorator| is_unreadable_parametrize(db, env, definition, decorator))
}

/// whether a mark may pass the argument `name` for the tests collected from `module` under
/// `classes`: a `parametrize` mark of one of the classes or of their hierarchies that names it or
/// whose names cannot be read, a `pytestmark` that may parametrize, or a decorator of one of the
/// classes other than a mark, which may wrap its methods as a class-level `mock.patch` does
fn marks_may_supply<'db>(
    db: &'db dyn Db,
    module: ProgramFile<'db>,
    classes: &[Definition<'db>],
    name: &Name,
) -> bool {
    marked_names(db, module, classes.into()).is_none_or(|names| names.contains(name))
}

/// the names the marks of a test collected from `module` under `classes` may pass directly, or
/// `None` when they may pass any (see [`marks_may_supply`])
#[allow(
    clippy::needless_pass_by_value,
    reason = "Salsa requires owned query keys, and lint expectations cannot observe diagnostics from the generated function"
)]
#[salsa::tracked(
    returns(as_deref),
    cycle_initial = |_, _, _, _, _| None,
    heap_size = ruff_memory_usage::heap_size,
)]
fn marked_names<'db>(
    db: &'db dyn Db,
    module: ProgramFile<'db>,
    classes: Box<[Definition<'db>]>,
) -> Option<Box<[Name]>> {
    let _home = project::HomeComputation::enter("pytest::marked_names");
    let env = &ProgramEnvironment::from_file(module);
    let mut names = pytestmark_direct_names(db, env, global_scope(db, module))?;
    for class in marking_classes_of(db, &classes)? {
        let DefinitionKind::Class(class_ref) = class.kind(db) else {
            return None;
        };
        let parsed = parsed_module(db, class.python_file(db)).load(db);
        let class_node = class_ref.node(&parsed);
        for decorator in &class_node.decorator_list {
            if class_decorator_supplies_nothing(db, env, class, decorator) {
                continue;
            }
            if !is_mark(db, env, class, decorator)
                || is_unreadable_parametrize(db, env, class, decorator)
            {
                return None;
            }
            names.extend(decorator_passed_names(db, env, class, decorator));
        }
        let body = semantic_index(db, class.program_file(db))
            .node_scope(NodeWithScopeRef::Class(class_node))
            .to_scope_id(db, class.program_file(db));
        names.extend(pytestmark_direct_names(db, env, body)?);
    }
    Some(names.into_boxed_slice())
}

/// whether `decorator` of the class `class` certainly passes the tests of the class no argument:
///
/// - `typing.final`, which sets `__final__` on the class and gives it back
/// - `basedpython_extensions.abstract`, which gives a class back as it is
/// - a modifier of a `.by` class, `final class` or `data class`, which wraps none of its methods
/// - a `unittest.mock` patch, whose mocks the signature pytest reads leaves out (see
///   [`arguments::fixture_argument_names`])
///
/// any other decorator may do anything to the methods: a declared return of its argument's type
/// says nothing about it, as `def with_cases(cls: T) -> T` may apply a `parametrize` mark to each
pub(super) fn class_decorator_supplies_nothing<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: Definition<'db>,
    decorator: &ast::Decorator,
) -> bool {
    let file = class.program_file(db).file(db);
    if let ast::Expr::Name(name) = &decorator.expression
        && name.ctx == ast::ExprContext::Invalid
        && file.source_type(db).is_basedpython()
    {
        return true;
    }
    if let Type::FunctionLiteral(function) =
        definition_expression_type(db, class, &decorator.expression)
        && matches!(
            function.known(db),
            Some(KnownFunction::Final | KnownFunction::Abstract)
        )
    {
        return true;
    }
    !matches!(
        arguments::class_mock_patch(db, env, class, decorator),
        arguments::MockPatch::NotAPatch
    )
}

/// whether `decorator` of the function or class `definition` defines is certainly a pytest mark,
/// written where it is used or held by a variable, which stores itself on what it decorates and
/// gives it back
fn is_mark(
    db: &dyn Db,
    env: &ProgramEnvironment<'_>,
    definition: Definition<'_>,
    decorator: &ast::Decorator,
) -> bool {
    marks::read_mark(db, env, definition, &decorator.expression, &mut |_, _| {})
        == marks::MarkReading::Read
}

/// the names a mark passes a test directly
pub(super) enum MarkDirect {
    /// the expression is no mark
    NotAMark,
    Names(Vec<Name>),
    /// a `parametrize` mark whose names are not read, or a mark that is not read
    Any,
}

/// the names the mark `mark`, written in the scope of `definition`, passes a test directly: those
/// of a `parametrize` mark (see [`marks::read_mark`]). values of it that pass different names may
/// pass any
pub(super) fn mark_direct_names<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    definition: Definition<'db>,
    mark: &ast::Expr,
) -> MarkDirect {
    mark_parametrize_names(db, env, definition, mark, parametrize_direct_names)
}

/// the names the `parametrize` marks `mark` makes give, each as `select` reads them from the mark's
/// arguments, or `None` where it does not read them (see [`mark_direct_names`])
fn mark_parametrize_names<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    definition: Definition<'db>,
    mark: &ast::Expr,
    select: fn(&'db dyn Db, &marks::MarkArguments<'_, 'db>) -> Option<Vec<Name>>,
) -> MarkDirect {
    let mut agreed: Option<Vec<Name>> = None;
    let mut any = false;
    let reading = marks::read_mark(db, env, definition, mark, &mut |name, arguments| {
        let passed = if name == "parametrize" {
            select(db, arguments)
        } else {
            Some(Vec::new())
        };
        match (passed, &agreed) {
            (None, _) => any = true,
            (Some(passed), Some(agreed)) if *agreed != passed => any = true,
            (Some(_), Some(_)) => {}
            (Some(passed), None) => agreed = Some(passed),
        }
    });
    match reading {
        marks::MarkReading::NotAMark => MarkDirect::NotAMark,
        marks::MarkReading::Unreadable => MarkDirect::Any,
        marks::MarkReading::Read if any => MarkDirect::Any,
        marks::MarkReading::Read => MarkDirect::Names(agreed.unwrap_or_default()),
    }
}

/// the names a `parametrize` mark given `arguments` passes directly, or `None` when they are not
/// read
fn parametrize_direct_names<'db>(
    db: &'db dyn Db,
    arguments: &marks::MarkArguments<'_, 'db>,
) -> Option<Vec<Name>> {
    if arguments.is_unreadable() {
        return None;
    }
    let (_, argnames) = arguments.value("argnames", 0)?;
    let names = parametrize_names(argnames)?;
    let indirect = match arguments.value("indirect", 2) {
        Some((definition, indirect)) => Indirect::of_value(db, indirect, &|expression| {
            Some(decorator_expression_type(db, definition, expression))
        }),
        None => Indirect::None,
    };
    Some(
        names
            .into_iter()
            .filter(|name| indirect.may_pass_directly(name))
            .collect(),
    )
}

/// the names a `parametrize` mark given `arguments` certainly passes directly, or `None` when they
/// are not read
fn parametrize_certainly_direct_names<'db>(
    db: &'db dyn Db,
    arguments: &marks::MarkArguments<'_, 'db>,
) -> Option<Vec<Name>> {
    if arguments.is_unreadable() {
        return None;
    }
    let (_, argnames) = arguments.value("argnames", 0)?;
    let names = parametrize_names(argnames)?;
    let indirect = match arguments.value("indirect", 2) {
        Some((definition, indirect)) => Indirect::of_value(db, indirect, &|expression| {
            Some(decorator_expression_type(db, definition, expression))
        }),
        None => Indirect::None,
    };
    Some(
        names
            .into_iter()
            .filter(|name| indirect.passes_directly(name))
            .collect(),
    )
}

/// the names the `parametrize` marks of the `pytestmark` a module or class body binds certainly
/// pass directly: none when what it holds is not known (see [`cases::ordered_pytestmark`])
fn pytestmark_certainly_direct_names<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    scope: ScopeId<'db>,
) -> Vec<Name> {
    let mut names = Vec::new();
    for (definition, node) in cases::ordered_pytestmark(db, scope).unwrap_or_default() {
        let module = parsed_module(db, definition.python_file(db)).load(db);
        let Ok(mark) = <&ast::Expr>::try_from(module.get_by_index(node)) else {
            continue;
        };
        if let MarkDirect::Names(passed) = mark_parametrize_names(
            db,
            env,
            definition,
            mark,
            parametrize_certainly_direct_names,
        ) {
            names.extend(passed);
        }
    }
    names
}

/// every name a `parametrize` mark given `arguments` passes, directly or to the fixture of the
/// name, or `None` when they are not read
fn parametrize_listed_names<'db>(
    _db: &'db dyn Db,
    arguments: &marks::MarkArguments<'_, 'db>,
) -> Option<Vec<Name>> {
    if arguments.is_unreadable() {
        return None;
    }
    let (_, argnames) = arguments.value("argnames", 0)?;
    parametrize_names(argnames)
}

/// the names `decorator` of the function or class `definition` defines passes directly, as a
/// `parametrize` mark written there or held by a variable whose names are read
fn decorator_passed_names<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    definition: Definition<'db>,
    decorator: &ast::Decorator,
) -> Vec<Name> {
    match mark_direct_names(db, env, definition, &decorator.expression) {
        MarkDirect::Names(names) => names,
        MarkDirect::NotAMark | MarkDirect::Any => Vec::new(),
    }
}

/// the type of `expression`, part of a decorator of the function or class `definition` defines
///
/// a function's decorators are read without being applied: applying them reads the function's
/// signature, whose return type is recovered from the body, where the parameters are typed by the
/// fixtures they request. typing a fixture reads the marks of the tests that may use it, so a test
/// inferred whole for its marks would wait on every fixture down the ones it requests, each of
/// them part of one cycle that grows with the square of their number
pub(super) fn decorator_expression_type<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    expression: &ast::Expr,
) -> Type<'db> {
    match definition.kind(db) {
        // an expression of the function's body is typed where it is
        DefinitionKind::Function(_) => function_known_decorators(db, definition)
            .expression_type(expression)
            .unwrap_or_else(|| definition_expression_type(db, definition, expression)),
        // an unpacking types the value it unpacks on its own
        DefinitionKind::Assignment(assignment) if let Some(unpack) = assignment.unpack() => {
            crate::types::infer::infer_expression_types(
                db,
                unpack.value(db).expression(),
                crate::types::TypeContext::default(),
            )
            .try_expression_type(expression)
            .unwrap_or_else(Type::unknown)
        }
        _ => definition_expression_type(db, definition, expression),
    }
}

/// the functions `expression`, written in the scope of `definition`, may resolve to when it is
/// applied as a decorator, those of the standard library left out: a function it holds, or what a
/// call of one returns. `None` when what it holds is not read
fn decorator_functions<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    expression: &ast::Expr,
    depth: usize,
) -> Option<Vec<Definition<'db>>> {
    if depth > 8 {
        return None;
    }
    let held = match expression {
        ast::Expr::Name(name) => {
            marks::reaching_definitions(db, definition.program_file(db), name)?
        }
        ast::Expr::Attribute(attribute) => {
            let Type::ModuleLiteral(module) =
                decorator_expression_type(db, definition, &attribute.value)
            else {
                return None;
            };
            let file = module.module(db).file(db)?;
            let file = ProgramFile::new(db, file, definition.program_file(db).program(db));
            marks::module_definitions(db, file, attribute.attr.id())?
        }
        // a decorator factory: what the functions called return
        ast::Expr::Call(call) => {
            let mut returned = Vec::new();
            for factory in decorator_functions(db, definition, &call.func, depth + 1)? {
                returned.extend(returned_functions(db, factory)?);
            }
            return Some(returned);
        }
        _ => return None,
    };
    let mut functions = Vec::new();
    for held in held {
        if is_standard_library_definition(db, held) {
            continue;
        }
        let module = parsed_module(db, held.python_file(db)).load(db);
        match held.kind(db) {
            DefinitionKind::Function(_) => functions.push(held),
            DefinitionKind::Assignment(assignment) => {
                functions.extend(decorator_functions(
                    db,
                    held,
                    assignment.value(&module),
                    depth + 1,
                )?);
            }
            // an import is read through the module it imports from
            DefinitionKind::ImportFrom(import) => {
                let program_file = held.program_file(db);
                let importing = ty_module_resolver::ImportingFile::File(
                    program_file.file(db),
                    program_file.resolver_environment(db),
                );
                let name = ty_module_resolver::ModuleName::from_import_statement(
                    db,
                    importing,
                    import.import(&module),
                )
                .ok()?;
                let module_file =
                    ty_module_resolver::resolve_module(db, importing, &name)?.file(db)?;
                let module_file = ProgramFile::new(db, module_file, program_file.program(db));
                for source in
                    marks::module_definitions(db, module_file, &import.alias(&module).name.id)?
                {
                    if is_standard_library_definition(db, source) {
                        continue;
                    }
                    match source.kind(db) {
                        DefinitionKind::Function(_) => functions.push(source),
                        _ => return None,
                    }
                }
            }
            _ => return None,
        }
    }
    Some(functions)
}

/// the functions the function `factory` defines and returns, or `None` when it may return
/// anything else
fn returned_functions<'db>(
    db: &'db dyn Db,
    factory: Definition<'db>,
) -> Option<Vec<Definition<'db>>> {
    let DefinitionKind::Function(function) = factory.kind(db) else {
        return None;
    };
    if factory.file(db).is_stub(db) {
        return None;
    }
    let module = parsed_module(db, factory.python_file(db)).load(db);
    let node = function.node(&module);
    let mut returns = Vec::new();
    ruff_python_ast::statement_visitor::StatementVisitor::visit_body(
        &mut ReturnedValues {
            values: &mut returns,
        },
        &node.body,
    );
    let mut functions = Vec::new();
    for value in returns {
        let ast::Expr::Name(name) = value else {
            return None;
        };
        for held in marks::reaching_definitions(db, factory.program_file(db), name)? {
            match held.kind(db) {
                DefinitionKind::Function(_) => functions.push(held),
                _ => return None,
            }
        }
    }
    Some(functions)
}

/// whether the function `function` defines returns what it is given as its first parameter, and
/// nothing else
fn returns_first_parameter<'db>(db: &'db dyn Db, function: Definition<'db>) -> bool {
    let DefinitionKind::Function(node) = function.kind(db) else {
        return false;
    };
    if function.file(db).is_stub(db) {
        return false;
    }
    let module = parsed_module(db, function.python_file(db)).load(db);
    let node = node.node(&module);
    let Some(first) = node
        .parameters
        .posonlyargs
        .iter()
        .chain(&node.parameters.args)
        .next()
    else {
        return false;
    };
    let mut returns = Vec::new();
    ruff_python_ast::statement_visitor::StatementVisitor::visit_body(
        &mut ReturnedValues {
            values: &mut returns,
        },
        &node.body,
    );
    !returns.is_empty()
        && returns.iter().all(|value| {
            let ast::Expr::Name(name) = value else {
                return false;
            };
            name.id == first.name().id
                && marks::reaching_definitions(db, function.program_file(db), name).is_some_and(
                    |held| {
                        held.iter()
                            .all(|held| matches!(held.kind(db), DefinitionKind::Parameter(_)))
                    },
                )
        })
}

/// the values a function body returns, not counting those of the functions it defines
struct ReturnedValues<'a, 'ast> {
    values: &'a mut Vec<&'ast ast::Expr>,
}

impl<'ast> ruff_python_ast::statement_visitor::StatementVisitor<'ast> for ReturnedValues<'_, 'ast> {
    fn visit_stmt(&mut self, statement: &'ast ast::Stmt) {
        match statement {
            ast::Stmt::FunctionDef(_) | ast::Stmt::ClassDef(_) => {}
            ast::Stmt::Return(ast::StmtReturn {
                value: Some(value), ..
            }) => self.values.push(value),
            statement => ruff_python_ast::statement_visitor::walk_stmt(self, statement),
        }
    }
}

/// whether `callee` is the function or class the module `module` binds to `name`, resolved there
pub(super) fn is_known_module_symbol<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    callee: Type<'db>,
    module: KnownModule,
    name: &str,
) -> bool {
    let crate::place::Place::Defined(place) = known_module_symbol(db, env, module, name).place
    else {
        return false;
    };
    match (callee, place.ty) {
        (Type::ClassLiteral(callee), Type::ClassLiteral(symbol)) => callee == symbol,
        (callee, symbol) => callable_definition(db, callee)
            .is_some_and(|callee| Some(callee) == callable_definition(db, symbol)),
    }
}

/// the definition of the function a value of `ty` calls, bound to an instance or not
pub(super) fn callable_definition<'db>(db: &'db dyn Db, ty: Type<'db>) -> Option<Definition<'db>> {
    match ty {
        Type::FunctionLiteral(function) => Some(function.definition(db)),
        Type::BoundMethod(method) => Some(method.function(db)?.definition(db)),
        _ => None,
    }
}

/// the name of the method of the builtin `list` class `callee` is, bound to a list or not: the
/// function a `list` resolves that name to, wherever in its hierarchy that is defined
fn list_method_name<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    callee: Type<'db>,
) -> Option<&'db Name> {
    let definition = callable_definition(db, callee)?;
    let symbol = definition.place(db).as_symbol()?;
    let name = place_table(db, definition.scope(db)).symbol(symbol).name();
    let crate::place::Place::Defined(list) =
        known_module_symbol(db, env, KnownModule::Builtins, "list").place
    else {
        return None;
    };
    let crate::place::Place::Defined(member) = list.ty.member(db, env, name).place else {
        return None;
    };
    (callable_definition(db, member.ty) == Some(definition)).then_some(name)
}

/// whether `callee` is the method `name` of a `list` (see [`list_method_name`])
fn is_list_method<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    callee: Type<'db>,
    name: &str,
) -> bool {
    list_method_name(db, env, callee).is_some_and(|method| method == name)
}

/// whether `program_file` is a module of the standard library
fn is_standard_library(db: &dyn Db, program_file: ProgramFile<'_>) -> bool {
    file_to_module(db, program_file.resolver_file(db)).is_some_and(|module| {
        module
            .search_path(db)
            .is_some_and(ty_module_resolver::SearchPath::is_standard_library)
    })
}

/// whether a value of `ty` is a function, class or instance of a class of the standard library
fn is_standard_library_value<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> bool {
    let file = match ty {
        Type::FunctionLiteral(function) => function.program_file(db),
        Type::BoundMethod(method) => match method.function(db) {
            Some(function) => function.program_file(db),
            None => return false,
        },
        Type::ClassLiteral(class) => class.program_file(db),
        ty => match ty.nominal_class(db, env) {
            Some(class) => class.class_literal(db).program_file(db),
            None => return false,
        },
    };
    is_standard_library(db, file)
}

/// whether `definition` is one of the standard library's
fn is_standard_library_definition<'db>(db: &'db dyn Db, definition: Definition<'db>) -> bool {
    is_standard_library(db, definition.program_file(db))
}

/// whether the mark `mark`, written in the scope of `definition`, may have pytest skip a test before
/// it sets the test's fixtures up: a `skip` mark, a `skipif` mark whose condition may hold, or an
/// `xfail` mark whose `run` may be false. an expression that is not a mark gives no mark, and a mark
/// that is not read may be any
fn mark_may_skip(
    db: &dyn Db,
    env: &ProgramEnvironment<'_>,
    definition: Definition<'_>,
    mark: &ast::Expr,
) -> bool {
    let mut may_skip = false;
    let reading = marks::read_mark(db, env, definition, mark, &mut |name, arguments| {
        may_skip |= arguments_may_skip(db, env, name, arguments);
    });
    match reading {
        marks::MarkReading::NotAMark => false,
        marks::MarkReading::Unreadable => true,
        marks::MarkReading::Read => may_skip,
    }
}

/// whether the mark `name`, given `arguments`, may have pytest skip a test (see [`mark_may_skip`])
fn arguments_may_skip<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    name: &str,
    arguments: &marks::MarkArguments<'_, 'db>,
) -> bool {
    match name {
        "skip" => true,
        // pytest skips when any condition holds, and with none given
        "skipif" => {
            if arguments.is_unreadable() {
                return true;
            }
            let conditions = mark_conditions(arguments);
            conditions.is_empty()
                || conditions.iter().any(|(definition, condition)| {
                    !marks::runtime_condition(db, env, *definition, condition).is_always_false()
                })
        }
        // pytest skips a test given no parameter sets, and runs each set under its own marks
        "parametrize" => {
            if arguments.is_unreadable() {
                return true;
            }
            arguments
                .value("argvalues", 1)
                .is_none_or(|(definition, argvalues)| {
                    every_parameter_set_may_skip(db, env, definition, argvalues, 0)
                })
        }
        // an `xfail` whose conditions are all false does not apply
        "xfail" => {
            if arguments.is_unreadable() {
                return true;
            }
            let conditions = mark_conditions(arguments);
            if !conditions.is_empty()
                && conditions.iter().all(|(definition, condition)| {
                    marks::runtime_condition(db, env, *definition, condition).is_always_false()
                })
            {
                return false;
            }
            arguments.keyword("run").is_some_and(|(definition, run)| {
                !marks::runtime_condition(db, env, definition, run).is_always_true()
            })
        }
        _ => false,
    }
}

/// the conditions of a `skipif` or `xfail` mark given `arguments`: its `condition` keyword when it
/// is given, which pytest then reads alone, and otherwise its positional arguments
/// (`_pytest.skipping.evaluate_skip_marks`)
fn mark_conditions<'a, 'db>(
    arguments: &marks::MarkArguments<'a, 'db>,
) -> Vec<(Definition<'db>, &'a ast::Expr)> {
    match arguments.keyword("condition") {
        Some(condition) => vec![condition],
        None => arguments.positional().to_vec(),
    }
}

/// whether every parameter set `argvalues`, the values of a `parametrize` mark written in the
/// scope of `definition`, may have pytest skip the test: there are none, or each may (see
/// [`parameter_set_may_skip`]). a list or tuple display is read, also through a name that holds
/// one, and anything else may skip
fn every_parameter_set_may_skip<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    definition: Definition<'db>,
    argvalues: &ast::Expr,
    depth: usize,
) -> bool {
    let sets = match argvalues {
        ast::Expr::List(list) => &list.elts,
        ast::Expr::Tuple(tuple) => &tuple.elts,
        ast::Expr::Name(name) if depth < 8 => {
            let Some(held) = marks::reaching_definitions(db, definition.program_file(db), name)
            else {
                return true;
            };
            return held.is_empty()
                || held.iter().any(|held| {
                    let module = parsed_module(db, held.python_file(db)).load(db);
                    plugins::assigned_value(db, *held, &module).is_none_or(|value| {
                        every_parameter_set_may_skip(db, env, *held, value, depth + 1)
                    })
                });
        }
        _ => return true,
    };
    sets.iter()
        .all(|set| parameter_set_may_skip(db, env, definition, set))
}

/// whether `callee`, written in the scope of `definition`, is `pytest.param`
fn is_pytest_param<'db>(db: &'db dyn Db, definition: Definition<'db>, callee: &ast::Expr) -> bool {
    is_known_module_symbol(
        db,
        &ProgramEnvironment::from_file(definition.program_file(db)),
        decorator_expression_type(db, definition, callee),
        KnownModule::Pytest,
        "param",
    )
}

/// whether the parameter set `set`, written in the scope of `definition`, may have pytest skip the
/// test: a `pytest.param` whose marks may skip it or are not read, or a value that may be a
/// `ParameterSet` the checker does not read
fn parameter_set_may_skip<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    definition: Definition<'db>,
    set: &ast::Expr,
) -> bool {
    if set.is_starred_expr() {
        return true;
    }
    if let ast::Expr::Call(call) = set
        && is_pytest_param(db, definition, &call.func)
    {
        if call
            .arguments
            .keywords
            .iter()
            .any(|keyword| keyword.arg.is_none())
        {
            return true;
        }
        return match call
            .arguments
            .find_keyword("marks")
            .map(|keyword| &keyword.value)
        {
            None => false,
            Some(ast::Expr::List(list)) => list
                .elts
                .iter()
                .any(|mark| mark.is_starred_expr() || mark_may_skip(db, env, definition, mark)),
            Some(ast::Expr::Tuple(tuple)) => tuple
                .elts
                .iter()
                .any(|mark| mark.is_starred_expr() || mark_may_skip(db, env, definition, mark)),
            Some(mark) => {
                let mut read = false;
                let reading =
                    marks::read_mark(db, env, definition, mark, &mut |name, arguments| {
                        read |= arguments_may_skip(db, env, name, arguments);
                    });
                // what is not one mark, such as a name holding a list of them, is not read
                reading != marks::MarkReading::Read || read
            }
        };
    }
    // a value of no more precise a type than `object` may be one
    may_be(db, decorator_expression_type(db, definition, set), &|ty| {
        ty.is_dynamic()
            || ty.nominal_class(db, env).is_some_and(|class| {
                class.is_object(db)
                    || is_known_module_symbol(
                        db,
                        env,
                        Type::ClassLiteral(class.class_literal(db)),
                        KnownModule::PytestMarkStructures,
                        "ParameterSet",
                    )
            })
    })
}

/// hands `visit` each mark the `pytestmark` a module or class body binds holds, with the
/// definition whose scope it is written in. `false` when what it holds is not read: anything but
/// a mark, or a list or tuple display of them, maybe joined with `+` or held by a name
pub(super) fn pytestmark_elements<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
    visit: &mut dyn FnMut(Definition<'db>, &ast::Expr),
) -> bool {
    let table = place_table(db, scope);
    let Some(symbol) = table
        .symbol_id("pytestmark")
        .filter(|symbol| table.symbol(*symbol).is_bound())
    else {
        return true;
    };
    let mut definitions = Vec::new();
    for binding in use_def_map(db, scope).end_of_scope_symbol_bindings(symbol) {
        if let ty_python_core::definition::DefinitionState::Defined(definition) = binding.binding
            && marks::definition_may_run(db, definition)
            && !definitions.contains(&definition)
        {
            definitions.push(definition);
        }
    }
    if definitions.is_empty() {
        return false;
    }
    let mut read = true;
    let mut holders = vec![(scope.program_file(db), Name::new_static("pytestmark"))];
    for marks in &definitions {
        let held = held_marks(db, *marks);
        read &= held.read;
        for holder in &held.holders {
            if !holders.contains(holder) {
                holders.push(holder.clone());
            }
        }
        for element in &held.elements {
            let module = parsed_module(db, element.definition.python_file(db)).load(db);
            if let Ok(mark) = <&ast::Expr>::try_from(module.get_by_index(element.node)) {
                visit(element.definition, mark);
            }
        }
    }
    read && !lists_may_be_mutated(db, holders)
}

/// whether a list one of `holders`, each a name in a module, holds may be changed after it is made
/// (see [`list_may_be_mutated`])
fn lists_may_be_mutated<'db>(db: &'db dyn Db, mut holders: Vec<(ProgramFile<'db>, Name)>) -> bool {
    holders.sort_by(|(left_file, left), (right_file, right)| {
        left_file
            .file(db)
            .path(db)
            .as_str()
            .cmp(right_file.file(db).path(db).as_str())
            .then_with(|| left.cmp(right))
    });
    holders.dedup();
    holders
        .chunk_by(|(left, _), (right, _)| left == right)
        .any(|group| {
            list_may_be_mutated(
                db,
                group[0].0,
                group.iter().map(|(_, name)| name.clone()).collect(),
            )
        })
}

/// the marks the value `definition` assigns holds, each with the definition whose value holds it,
/// and the names the list is held under on the way to them, each with the module it is a name of
#[derive(Debug, Default, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
struct HeldMarks<'db> {
    elements: Box<[HeldElement<'db>]>,
    holders: Box<[(ProgramFile<'db>, Name)]>,
    /// `false` when what the value holds is not read: anything but a mark, or a list or tuple
    /// display of them, maybe joined with `+` or held by a name
    read: bool,
}

/// an element of a list of marks, in the module of the definition whose value holds it
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, get_size2::GetSize, salsa::SalsaValue)]
struct HeldElement<'db> {
    definition: Definition<'db>,
    node: ast::NodeIndex,
}

/// the marks the value `definition` assigns holds (see [`HeldMarks`]). a name read among a list's
/// own definitions, as a loop may, starts a fixpoint from a list that is not read
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _| HeldMarks::default(),
    heap_size = ruff_memory_usage::heap_size,
)]
fn held_marks<'db>(db: &'db dyn Db, definition: Definition<'db>) -> HeldMarks<'db> {
    fn collect<'db>(
        db: &'db dyn Db,
        definition: Definition<'db>,
        value: &ast::Expr,
        elements: &mut Vec<HeldElement<'db>>,
        holders: &mut Vec<(ProgramFile<'db>, Name)>,
    ) -> bool {
        let push = |elements: &mut Vec<_>, element: HeldElement<'db>| {
            if !elements.contains(&element) {
                elements.push(element);
            }
        };
        match value {
            ast::Expr::List(ast::ExprList { elts, .. })
            | ast::Expr::Tuple(ast::ExprTuple { elts, .. }) => {
                for mark in elts {
                    push(
                        elements,
                        HeldElement {
                            definition,
                            node: mark.node_index().load(),
                        },
                    );
                }
                !elts.iter().any(ast::Expr::is_starred_expr)
            }
            ast::Expr::BinOp(ast::ExprBinOp {
                left,
                op: ast::Operator::Add,
                right,
                ..
            }) => {
                collect(db, definition, left, elements, holders)
                    && collect(db, definition, right, elements, holders)
            }
            // a name holding a list of marks, which a single mark held by a name is not
            ast::Expr::Name(name)
                if !may_be_mark_decorator(
                    db,
                    &ProgramEnvironment::from_file(definition.program_file(db)),
                    decorator_expression_type(db, definition, value),
                ) =>
            {
                let Some(reaching) =
                    marks::reaching_definitions(db, definition.program_file(db), name)
                else {
                    return false;
                };
                let holder = (definition.program_file(db), name.id.clone());
                if !holders.contains(&holder) {
                    holders.push(holder);
                }
                let mut held = Vec::new();
                for reaching in reaching {
                    let Some(values) = marks::value_definitions(db, reaching) else {
                        return false;
                    };
                    // a list imported from another module may be changed there, by its name
                    // there
                    for value in &values {
                        if *value != reaching
                            && let Some(name) = value.name(db)
                        {
                            let holder = (value.program_file(db), Name::new(name));
                            if !holders.contains(&holder) {
                                holders.push(holder);
                            }
                        }
                    }
                    held.extend(values);
                }
                let mut read = !held.is_empty();
                for held in held {
                    let marks = held_marks(db, held);
                    read &= marks.read;
                    for element in &marks.elements {
                        push(elements, *element);
                    }
                    for holder in &marks.holders {
                        if !holders.contains(holder) {
                            holders.push(holder.clone());
                        }
                    }
                }
                read
            }
            mark => {
                push(
                    elements,
                    HeldElement {
                        definition,
                        node: mark.node_index().load(),
                    },
                );
                true
            }
        }
    }

    let _home = project::HomeComputation::enter("pytest::held_marks");
    let module = parsed_module(db, definition.python_file(db)).load(db);
    let mut elements = Vec::new();
    let mut holders = Vec::new();
    let read = plugins::assigned_value(db, definition, &module)
        .is_some_and(|value| collect(db, definition, value, &mut elements, &mut holders));
    HeldMarks {
        elements: elements.into_boxed_slice(),
        holders: holders.into_boxed_slice(),
        read,
    }
}

/// whether the list the names `holders` hold may be changed after it is made: a use of one of them,
/// or of a name that comes to hold it too, other than handing it to another name, such as
/// `pytestmark.append(...)` or `holder[0] = ...`, an augmented assignment to one, a read of a
/// `pytestmark` attribute, which may change a class's, or a call of the builtin `globals`, `vars`
/// or `locals`, which hands out the namespace that holds it. a list handed to an attribute or an
/// item, as `ns.marks = pytestmark` does, may be changed through it
#[allow(
    clippy::needless_pass_by_value,
    clippy::boxed_local,
    reason = "Salsa requires owned query keys, and lint expectations cannot observe diagnostics from the generated function"
)]
#[salsa::tracked(returns(copy), heap_size = ruff_memory_usage::heap_size)]
fn list_may_be_mutated<'db>(db: &'db dyn Db, file: ProgramFile<'db>, holders: Box<[Name]>) -> bool {
    struct Uses<'db> {
        db: &'db dyn Db,
        file: ProgramFile<'db>,
        holders: Vec<Name>,
        /// the names whose loads hand the list to another name, by the range of the load
        forwarding: Vec<ruff_text_size::TextRange>,
        mutated: bool,
    }

    impl Uses<'_> {
        /// whether `callee` may be the builtin `globals`, `vars` or `locals` (see
        /// [`marks::may_be_builtin`])
        fn is_namespace_builtin(&self, callee: &ast::Expr) -> bool {
            ["globals", "vars", "locals"]
                .iter()
                .any(|builtin| marks::names_builtin(self.db, self.file, callee, builtin))
        }
    }

    impl<'ast> ruff_python_ast::visitor::Visitor<'ast> for Uses<'_> {
        fn visit_stmt(&mut self, statement: &'ast ast::Stmt) {
            if let ast::Stmt::AugAssign(assign) = statement
                && let ast::Expr::Name(name) = assign.target.as_ref()
                && self.holders.contains(&name.id)
            {
                self.mutated = true;
            }
            ruff_python_ast::visitor::walk_stmt(self, statement);
        }

        fn visit_expr(&mut self, expression: &'ast ast::Expr) {
            match expression {
                ast::Expr::Name(name)
                    if name.ctx.is_load()
                        && self.holders.contains(&name.id)
                        && !self.forwarding.contains(&name.range) =>
                {
                    self.mutated = true;
                }
                ast::Expr::Attribute(attribute) if attribute.attr.as_str() == "pytestmark" => {
                    self.mutated |= attribute.ctx.is_load() || attribute.ctx.is_del();
                    ruff_python_ast::visitor::walk_expr(self, expression);
                }
                ast::Expr::Call(call) if self.is_namespace_builtin(&call.func) => {
                    self.mutated = true;
                }
                expression => ruff_python_ast::visitor::walk_expr(self, expression),
            }
        }
    }

    /// the names a list held by `holders` is handed to, and the loads that hand it
    struct Forwarding {
        holders: Vec<Name>,
        forwarding: Vec<ruff_text_size::TextRange>,
    }

    impl<'ast> ruff_python_ast::statement_visitor::StatementVisitor<'ast> for Forwarding {
        fn visit_stmt(&mut self, statement: &'ast ast::Stmt) {
            let (targets, value): (Vec<&ast::Expr>, Option<&ast::Expr>) = match statement {
                ast::Stmt::Assign(assign) => (assign.targets.iter().collect(), Some(&assign.value)),
                ast::Stmt::AnnAssign(assign) => (vec![&*assign.target], assign.value.as_deref()),
                statement => {
                    ruff_python_ast::statement_visitor::walk_stmt(self, statement);
                    return;
                }
            };
            // a list handed to anything but a name is a use the names are not followed through
            if let Some(ast::Expr::Name(source)) = value
                && self.holders.contains(&source.id)
                && targets.iter().all(|target| target.is_name_expr())
            {
                if !self.forwarding.contains(&source.range) {
                    self.forwarding.push(source.range);
                }
                for target in targets {
                    if let ast::Expr::Name(target) = target
                        && !self.holders.contains(&target.id)
                    {
                        self.holders.push(target.id.clone());
                    }
                }
            }
        }
    }

    let _home = project::HomeComputation::enter("pytest::list_may_be_mutated");
    let parsed = parsed_module(db, file.python_file(db)).load(db);
    let mut forwarding = Forwarding {
        holders: holders.to_vec(),
        forwarding: Vec::new(),
    };
    // a name the list is handed to may hand it on in turn
    loop {
        let known = forwarding.holders.len();
        ruff_python_ast::statement_visitor::StatementVisitor::visit_body(
            &mut forwarding,
            parsed.suite(),
        );
        if forwarding.holders.len() == known {
            break;
        }
    }
    let mut uses = Uses {
        db,
        file,
        holders: forwarding.holders,
        forwarding: forwarding.forwarding,
        mutated: false,
    };
    ruff_python_ast::visitor::Visitor::visit_body(&mut uses, parsed.suite());
    uses.mutated
}

/// whether `decorator` of the function or class `definition` defines is a `parametrize` mark whose
/// names cannot be read, or a mark held in a way that is not read
fn is_unreadable_parametrize(
    db: &dyn Db,
    env: &ProgramEnvironment<'_>,
    definition: Definition<'_>,
    decorator: &ast::Decorator,
) -> bool {
    matches!(
        mark_direct_names(db, env, definition, &decorator.expression),
        MarkDirect::Any
    )
}

/// the names the `parametrize` marks of the `pytestmark` a module or class body binds pass
/// directly, `None` when they cannot be read: a `pytestmark` holding anything but marks, or a
/// `parametrize` mark whose names are not literal
fn pytestmark_direct_names<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    scope: ScopeId<'db>,
) -> Option<Vec<Name>> {
    let mut names = Vec::new();
    let mut known = true;
    let read = pytestmark_elements(db, scope, &mut |definition, mark| match mark_direct_names(
        db, env, definition, mark,
    ) {
        MarkDirect::Names(passed) => names.extend(passed),
        MarkDirect::NotAMark | MarkDirect::Any => known = false,
    });
    (read && known).then_some(names)
}

/// `true` if `ty` is an instance of pytest's `MarkGenerator` — the type of
/// `pytest.mark`, whose `.parametrize` attribute builds the decorator.
fn is_mark_generator<'db>(db: &'db dyn Db, env: &ProgramEnvironment<'db>, ty: Type<'db>) -> bool {
    let Some(class) = ty
        .nominal_class(db, env)
        .and_then(|class| class.class_literal(db).as_static())
    else {
        return false;
    };
    class.name(db).as_str() == "MarkGenerator"
        && file_to_module(db, class.program_file(db).resolver_file(db))
            .and_then(|module| module.known(db))
            == Some(KnownModule::PytestMarkStructures)
}

/// whether `ty` is an instance of pytest's `MarkDecorator`, a mark, or of a subclass of it
fn is_mark_decorator<'db>(db: &'db dyn Db, env: &ProgramEnvironment<'db>, ty: Type<'db>) -> bool {
    ty.nominal_class(db, env).is_some_and(|class| {
        class.iter_mro(db).any(|base| {
            base.into_class()
                .and_then(|base| base.static_class_literal_and_specialization(db))
                .is_some_and(|(base, _)| {
                    base.name(db).as_str() == "MarkDecorator"
                        && file_to_module(db, base.program_file(db).resolver_file(db))
                            .and_then(|module| module.known(db))
                            == Some(KnownModule::PytestMarkStructures)
                })
        })
    })
}

/// whether `ty` may be an instance of pytest's `MarkGenerator`: it is one, or a union or an
/// intersection that may hold one. a type the checker cannot see into holds only what cannot be
/// seen, as everywhere else: a decorator of that type may change the test's signature, which leaves
/// its parameters unchecked (see `arguments`), and a `pytestmark` that holds a value of it is not
/// read
fn may_be_mark_generator<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> bool {
    may_be(db, ty, &|ty| is_mark_generator(db, env, ty))
}

/// whether `ty` may be a mark (see [`may_be_mark_generator`])
fn may_be_mark_decorator<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> bool {
    may_be(db, ty, &|ty| is_mark_decorator(db, env, ty))
}

/// whether a value of `ty` may be one `is_one` says is: an element of a union or a positive one of
/// an intersection may be
fn may_be<'db>(db: &'db dyn Db, ty: Type<'db>, is_one: &dyn Fn(Type<'db>) -> bool) -> bool {
    match ty {
        Type::Union(union) => union
            .elements(db)
            .iter()
            .any(|element| may_be(db, *element, is_one)),
        Type::Intersection(intersection) => intersection
            .positive(db)
            .iter()
            .any(|element| may_be(db, *element, is_one)),
        ty => is_one(ty),
    }
}

/// a `@pytest.mark.parametrize` marker on a test, with the expressions a
/// check anchors its diagnostics to.
pub(in crate::types) struct ParametrizeMarker<'ast> {
    /// the `argnames` expression
    argnames: &'ast ast::Expr,
    /// the names parsed out of `argnames`
    names: Vec<Name>,
    /// the `argvalues` expression, when one is supplied
    argvalues: Option<&'ast ast::Expr>,
    /// which of the names it passes to the fixtures of those names
    indirect: Indirect,
}

/// which names a `parametrize` mark passes to the fixture of each name, as `request.param`, rather
/// than to the test, which then receives what that fixture provides
/// (`_pytest.fixtures._resolve_args_directness`)
enum Indirect {
    /// none: `indirect=False`, or no `indirect`
    None,
    /// every one: `indirect=True`
    All,
    /// those a list or tuple of names gives
    Names(Vec<Name>),
    /// which is not known
    Unknown,
}

impl Indirect {
    /// reads the `indirect` argument of the `parametrize` call `call`, whose expressions
    /// `expression_type` types
    fn of<'db>(
        db: &'db dyn Db,
        call: &ast::ExprCall,
        expression_type: &dyn Fn(&ast::Expr) -> Option<Type<'db>>,
    ) -> Self {
        let Some(indirect) = call.arguments.find_argument_value("indirect", 2) else {
            return Self::None;
        };
        Self::of_value(db, indirect, expression_type)
    }

    /// reads `indirect`, the `indirect` argument of a `parametrize` mark, whose expressions
    /// `expression_type` types
    fn of_value<'db>(
        db: &'db dyn Db,
        indirect: &ast::Expr,
        expression_type: &dyn Fn(&ast::Expr) -> Option<Type<'db>>,
    ) -> Self {
        let elements = match indirect {
            ast::Expr::List(list) => &list.elts,
            ast::Expr::Tuple(tuple) => &tuple.elts,
            indirect => {
                // pytest takes a `bool` for all or none, and iterates any other sequence for
                // names, a string by its characters
                let Some(ty) = expression_type(indirect) else {
                    return Self::Unknown;
                };
                return if ty == Type::bool_literal(true) {
                    Self::All
                } else if ty == Type::bool_literal(false) {
                    Self::None
                } else if let Some(string) = ty.as_string_literal() {
                    Self::Names(
                        string
                            .value(db)
                            .chars()
                            .map(|character| Name::new(character.encode_utf8(&mut [0; 4])))
                            .collect(),
                    )
                } else {
                    Self::Unknown
                };
            }
        };
        elements
            .iter()
            .map(|element| {
                element
                    .as_string_literal_expr()
                    .map(|literal| Name::new(literal.value.to_str()))
            })
            .collect::<Option<_>>()
            .map_or(Self::Unknown, Self::Names)
    }

    /// whether the mark may pass `name` to the test itself
    fn may_pass_directly(&self, name: &Name) -> bool {
        match self {
            Self::None | Self::Unknown => true,
            Self::All => false,
            Self::Names(names) => !names.contains(name),
        }
    }

    /// whether the mark certainly passes `name` to the test itself
    fn passes_directly(&self, name: &Name) -> bool {
        match self {
            Self::None => true,
            Self::All | Self::Unknown => false,
            Self::Names(names) => !names.contains(name),
        }
    }

    /// whether the mark passes `name` to the fixture of that name: `None` when that is not known
    fn passes_indirectly(&self, name: &Name) -> Option<bool> {
        match self {
            Self::None => Some(false),
            Self::All => Some(true),
            Self::Names(names) => Some(names.contains(name)),
            Self::Unknown => None,
        }
    }
}

impl ParametrizeMarker<'_> {
    /// the names the marker certainly passes to the test itself
    fn certainly_direct_names(self) -> impl Iterator<Item = Name> {
        let indirect = self.indirect;
        self.names
            .into_iter()
            .filter(move |name| indirect.passes_directly(name))
    }

    /// whether the marker passes `name` to the fixture of that name: `None` when that is not known
    fn passes_indirectly(&self, name: &Name) -> Option<bool> {
        self.indirect.passes_indirectly(name)
    }
}

/// whether pytest may check a `parametrize` mark of `function`, a test, that names `name` against a
/// fixture closure holding `name`: the names it asks the fixtures for, and those the fixtures it uses
/// ask for in turn (see [`closure`])
pub(in crate::types) fn may_use_fixture_name<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
    name: &Name,
) -> bool {
    arguments::fixture_argument_names(db, function).is_none_or(|names| names.contains(name))
        || closure::fixture_closure(db, function).is_none_or(|closure| closure.contains(name))
}

/// the `@pytest.mark.parametrize` marker `decorator` applies to the function or class
/// `definition` defines. `None` when `decorator` is any other decorator, or when its argnames are
/// not static literals (dynamic → not checkable).
pub(in crate::types) fn parametrize_marker<'ast>(
    db: &dyn Db,
    env: &ProgramEnvironment<'_>,
    definition: Definition<'_>,
    decorator: &'ast ast::Decorator,
) -> Option<ParametrizeMarker<'ast>> {
    let ast::Expr::Call(call) = &decorator.expression else {
        return None;
    };
    parametrize_call(db, env, definition, call)
}

/// the `pytest.mark.parametrize(...)` mark `call` makes in the scope of `definition`, as
/// [`parametrize_marker`] reads one
fn parametrize_call<'ast>(
    db: &dyn Db,
    env: &ProgramEnvironment<'_>,
    definition: Definition<'_>,
    call: &'ast ast::ExprCall,
) -> Option<ParametrizeMarker<'ast>> {
    parametrize_call_typed(db, env, call, &|expression| {
        Some(decorator_expression_type(db, definition, expression))
    })
}

/// the `pytest.mark.parametrize(...)` mark `call` makes, as [`parametrize_call`] reads one, with its
/// expressions typed by `expression_type`
fn parametrize_call_typed<'ast, 'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    call: &'ast ast::ExprCall,
    expression_type: &dyn Fn(&ast::Expr) -> Option<Type<'db>>,
) -> Option<ParametrizeMarker<'ast>> {
    let ast::Expr::Attribute(attribute) = call.func.as_ref() else {
        return None;
    };
    if attribute.attr.as_str() != "parametrize" {
        return None;
    }
    if !expression_type(attribute.value.as_ref()).is_some_and(|ty| is_mark_generator(db, env, ty)) {
        return None;
    }
    let argnames = call.arguments.find_argument_value("argnames", 0)?;
    Some(ParametrizeMarker {
        names: parametrize_names(argnames)?,
        argnames,
        argvalues: call.arguments.find_argument_value("argvalues", 1),
        indirect: Indirect::of(db, call, expression_type),
    })
}

/// the names the `parametrize` marks among the decorators of the function `definition` defines may
/// pass it directly, read without applying the decorators, or `None` when one may pass any: a
/// `parametrize` mark whose names are not literal
///
/// applying a decorator reads the function's signature, and a return type recovered from the body
/// infers the body, whose parameters may be typed by what the marks of other tests pass
pub(super) fn decorator_direct_names<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    definition: Definition<'db>,
) -> Option<Vec<Name>> {
    let DefinitionKind::Function(function) = definition.kind(db) else {
        return Some(Vec::new());
    };
    let module = parsed_module(db, definition.python_file(db)).load(db);
    let mut names = Vec::new();
    for decorator in &function.node(&module).decorator_list {
        match mark_direct_names(db, env, definition, &decorator.expression) {
            MarkDirect::Names(passed) => names.extend(passed),
            MarkDirect::Any => return None,
            MarkDirect::NotAMark => {}
        }
    }
    Some(names)
}

/// the parameter names `@pytest.mark.parametrize` may supply to `function` directly, marking it or
/// a class it is defined in.
///
/// pytest passes these as ordinary arguments from the marker's value rows, so
/// they are not fixture requests: they neither resolve against the registry
/// nor take a fixture's type. a name the marker passes indirectly is not one: the test receives
/// what the fixture of that name provides
#[salsa::tracked(returns(ref), heap_size = ruff_memory_usage::heap_size)]
pub(in crate::types) fn parametrized_names(
    db: &dyn Db,
    function: FunctionType<'_>,
) -> ParametrizedNames {
    let _home = project::HomeComputation::enter("pytest::parametrized_names");
    marked_parametrize_names(db, function, parametrize_direct_names)
}

/// every name the `parametrize` marks of `function`, or of a class it is defined in, pass, whether
/// to the function or to the fixture of the name (see [`parametrized_names`])
pub(super) fn listed_parametrize_names(
    db: &dyn Db,
    function: FunctionType<'_>,
) -> ParametrizedNames {
    marked_parametrize_names(db, function, parametrize_listed_names)
}

/// the names the `parametrize` marks of `function`, or of a class it is defined in, give, each as
/// `select` reads them from a mark's arguments
fn marked_parametrize_names<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
    select: fn(&'db dyn Db, &marks::MarkArguments<'_, 'db>) -> Option<Vec<Name>>,
) -> ParametrizedNames {
    let env = &ProgramEnvironment::from_file(function.program_file(db));
    let file = function.file(db);
    let module = parsed_module(db, function.python_file(db)).load(db);
    let definition = function.definition(db);
    let mut parametrized = ParametrizedNames::default();
    let mut read = |definition: Definition<'db>, decorators: &[ast::Decorator]| {
        for decorator in decorators {
            match mark_parametrize_names(db, env, definition, &decorator.expression, select) {
                MarkDirect::Names(passed) => parametrized.names.extend(passed),
                MarkDirect::Any => parametrized.any = true,
                MarkDirect::NotAMark => {}
            }
        }
    };
    read(definition, &function.node(db, file, &module).decorator_list);
    for class in marking_classes(db, definition).into_iter().flatten() {
        let DefinitionKind::Class(class_ref) = class.kind(db) else {
            continue;
        };
        let module = parsed_module(db, class.python_file(db)).load(db);
        read(class, &class_ref.node(&module).decorator_list);
    }
    parametrized.names.shrink_to_fit();
    parametrized
}

/// the names `parametrize` marks pass a function directly (see [`parametrized_names`])
#[derive(Debug, Default, Eq, PartialEq, get_size2::GetSize)]
pub(in crate::types) struct ParametrizedNames {
    /// a mark whose names are not read may pass any name
    any: bool,
    names: FxHashSet<Name>,
}

impl ParametrizedNames {
    /// whether a mark may pass `name`
    fn may_pass(&self, name: &Name) -> bool {
        self.any || self.names.contains(name)
    }
}

/// the classes whose marks a test method collected from them carries: each class it is defined
/// in, with that class's bases. `None` when a base is not statically known
fn marking_classes<'db>(db: &'db dyn Db, method: Definition<'db>) -> Option<Vec<Definition<'db>>> {
    let classes: Vec<Definition<'db>> = fixtures::enclosing_classes(db, method).collect();
    marking_classes_of(db, &classes)
}

/// the classes whose marks a test collected under `classes` carries: each of them, with its bases.
/// `None` when a base is not statically known
pub(super) fn marking_classes_of<'db>(
    db: &'db dyn Db,
    collected_under: &[Definition<'db>],
) -> Option<Vec<Definition<'db>>> {
    let mut classes = Vec::new();
    for class in collected_under.iter().copied() {
        for base in original_class_type(db, class)?.iter_mro(db) {
            match base {
                ClassBase::Class(base) if base.is_object(db) => {}
                ClassBase::Class(base) => {
                    let (base, _) = base.static_class_literal_and_specialization(db)?;
                    classes.push(base.definition(db));
                }
                ClassBase::Protocol | ClassBase::Generic | ClassBase::TypedDict(_) => {}
                ClassBase::Any | ClassBase::Dynamic(_) | ClassBase::Divergent(_) => return None,
            }
        }
    }
    Some(classes)
}

/// the type an unannotated parameter named `name` of `function` receives.
///
/// pytest binds such a parameter by name from the fixture registry, so the
/// body sees the fixture's provided type rather than an implicit `Unknown`.
/// `None` — leaving the parameter gradual — when `function` is not a pytest
/// function, when pytest does not ask a fixture for the parameter, when the name
/// is supplied by `parametrize` instead, or when no fixture resolves or the
/// resolved one's type cannot be derived.
///
/// it is read off the function's home, where it is written (see [`home_lookup`] and
/// [`values::home_direct_values`]): what pytest gives it anywhere else is checked there
pub(in crate::types) fn injected_parameter_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    function: FunctionType<'db>,
    name: &str,
) -> Option<Type<'db>> {
    let role = function_framework_role(db, function)?;
    if !role.is_pytest() {
        return None;
    }
    let name = Name::new(name);
    // a name a `parametrize` mark passes a test directly is the mark's value, whichever fixture
    // of the name there is
    if role == FunctionFrameworkRole::PytestTest
        && RoleReading::Home
            .argument_names(db, function)
            .unwrap_or_default()
            .contains(&name)
        && let Some(values) = values::home_direct_values(db, function.definition(db), &name)
    {
        return match values {
            values::DirectValues::Read(values) => {
                passed_type(db, env, values.iter().map(|value| value.ty))
            }
            values::DirectValues::Unread => None,
        };
    }
    if !RoleReading::Home.is_fixture_request(db, function, &name) {
        return None;
    }
    let file = env.program_file_of(db, function.file(db));
    match resolution_of(db, env, file, home_lookup(db, function, &name)) {
        FixtureResolution::Resolved(fixture) => fixture.provided_type,
        FixtureResolution::Undetermined | FixtureResolution::Missing => None,
    }
}

/// the type of a parameter pytest passes one of `values`, `None` where that is a gradual type or
/// one of type variables nothing solves
fn passed_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    values: impl IntoIterator<Item = Type<'db>>,
) -> Option<Type<'db>> {
    let ty = UnionType::from_elements(db, env, values);
    (!ty.is_dynamic() && !ty.has_typevar(db, env)).then_some(ty)
}

/// whether the `parametrize` marks of `function`, a test, pass its parameter `name` directly
pub(in crate::types) fn is_parametrized_parameter<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
    name: &Name,
) -> bool {
    parametrized_parameter_values(db, function, name).is_some()
}

/// what the `parametrize` marks of `function`, a test, pass its parameter `name` directly, where
/// it is one pytest passes an argument for: one it would ask the fixtures for, which has no
/// default and can be passed by keyword (see [`requested_fixture_names`])
fn parametrized_parameter_values<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
    name: &Name,
) -> Option<&'db values::DirectValues<'db>> {
    if collected_role(db, function) != Some(FunctionFrameworkRole::PytestTest)
        || !requested_fixture_names(db, function).contains(name)
    {
        return None;
    }
    values::direct_values(db, function.definition(db), name)
}

/// a value a `parametrize` mark passes a test's parameter, at the expression that writes it
pub(in crate::types) struct ParametrizedValue<'db> {
    value: values::PassedValue<'db>,
}

impl<'db> ParametrizedValue<'db> {
    /// the module the value is written in
    fn file(&self, db: &'db dyn Db) -> ProgramFile<'db> {
        self.value.definition.program_file(db)
    }

    fn range(&self) -> TextRange {
        self.value.range
    }

    /// the value's type as the value of a binding that declares `declared`, `x: declared = value`
    /// (see [`values::PassedValue::declared_as`])
    fn declared_as(&self, db: &'db dyn Db, declared: Type<'db>) -> Type<'db> {
        self.value.declared_as(db, declared)
    }
}

/// the values the `parametrize` marks of `function`, a test, pass its parameter `name` directly,
/// where every one of them is read (see [`values`])
pub(in crate::types) fn parametrized_values<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
    name: &Name,
) -> Option<Vec<ParametrizedValue<'db>>> {
    let values::DirectValues::Read(values) = parametrized_parameter_values(db, function, name)?
    else {
        return None;
    };
    Some(
        values
            .iter()
            .map(|value| ParametrizedValue { value: *value })
            .collect(),
    )
}

/// the values the `parametrize` marks of `function`, a test, pass its parameter `name` directly
/// where it is written, its home, where every one of them is read (see
/// [`values::home_direct_values`]): what its body is typed with. whether `function` is a test is
/// read the check pass's way, off the whole project (see [`collected_role`])
pub(in crate::types) fn parametrized_values_at_home<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
    name: &Name,
) -> Option<Vec<ParametrizedValue<'db>>> {
    if collected_role(db, function) != Some(FunctionFrameworkRole::PytestTest)
        || !requested_fixture_names(db, function).contains(name)
    {
        return None;
    }
    let values::DirectValues::Read(values) =
        values::home_direct_values(db, function.definition(db), name)?
    else {
        return None;
    };
    Some(
        values
            .iter()
            .map(|value| ParametrizedValue { value: *value })
            .collect(),
    )
}

/// the function, a test or a fixture, whose `request` parameter `receiver`, of type
/// `receiver_type`, read in `file`, certainly is: the `FixtureRequest` pytest makes for it
fn request_owner<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: ProgramFile<'db>,
    receiver: &ast::ExprName,
    receiver_type: Type<'db>,
    roles: RoleReading,
) -> Option<FunctionType<'db>> {
    if receiver.id != "request" {
        return None;
    }
    let request = request_instance(db, env, "FixtureRequest")?;
    if !receiver_type.is_subtype_of(db, env, request) {
        return None;
    }
    let [parameter] = marks::reaching_definitions(db, file, receiver)?[..] else {
        return None;
    };
    let DefinitionKind::Parameter(_) = parameter.kind(db) else {
        return None;
    };
    let ty_python_core::scope::NodeWithScopeKind::Function(function) = parameter.scope(db).node(db)
    else {
        return None;
    };
    let module = parsed_module(db, parameter.python_file(db)).load(db);
    let definition = semantic_index(db, parameter.program_file(db))
        .expect_single_definition(db, function.node(&module));
    let function = infer_definition_types(db, definition).function_type(definition)?;
    (roles
        .role(db, function)
        .is_some_and(FunctionFrameworkRole::is_pytest)
        && matches!(
            roles.lookup(db, function, &receiver.id),
            FixtureLookup::Request
        ))
    .then_some(function)
}

/// the type of `request.param`, read off `receiver`, of type `receiver_type`, in `file`: the union
/// of what pytest may pass the fixture as its parameter at its home, where `receiver` is the
/// `request` parameter pytest gives a fixture and that is all read (see
/// [`values::home_request_params`]). `None` anywhere else
pub(in crate::types) fn request_param_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: ProgramFile<'db>,
    receiver: &ast::ExprName,
    receiver_type: Type<'db>,
) -> Option<Type<'db>> {
    request_param_site(db, env, file, receiver, receiver_type).map(|(_, ty)| ty)
}

/// the fixture whose `request.param`, read off `receiver`, of type `receiver_type`, in `file`, is
/// typed by [`request_param_type`], with that type
fn request_param_site<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: ProgramFile<'db>,
    receiver: &ast::ExprName,
    receiver_type: Type<'db>,
) -> Option<(FunctionType<'db>, Type<'db>)> {
    let function = request_owner(db, env, file, receiver, receiver_type, RoleReading::Home)?;
    if function_framework_role(db, function) != Some(FunctionFrameworkRole::PytestFixture) {
        return None;
    }
    let values = values::home_request_params(db, function.definition(db))?;
    Some((
        function,
        passed_type(db, env, values.iter().map(|value| value.ty))?,
    ))
}

/// the function, a test or a fixture, whose `request` the `request.param` at `attribute`, read off
/// `receiver`, of type `receiver_type`, in `scope`, is read off, where pytest never passes it a
/// parameter and the `AttributeError` the read raises certainly fails the test that runs it
///
/// pytest sets `param` on the `request` it makes for a fixture only when it passes the fixture a
/// parameter (`SubRequest.__init__`): one of its `params`, or a value a `parametrize` mark passes
/// it indirectly. it never sets it on the one it makes for a test. whether a fixture is passed one
/// is read as the type of `request.param` is (see [`values::request_params`]), and where the read
/// certainly fails as for `getfixturevalue` (see [`fixture_values::fails_where_evaluated`])
pub(in crate::types) fn missing_request_param<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    scope: ScopeId<'db>,
    attribute: &ast::ExprAttribute,
    receiver: &ast::ExprName,
    receiver_type: Type<'db>,
) -> Option<FunctionType<'db>> {
    let file = scope.program_file(db);
    let function = request_owner(
        db,
        env,
        file,
        receiver,
        receiver_type,
        RoleReading::Collected,
    )?;
    if function_framework_role(db, function) == Some(FunctionFrameworkRole::PytestFixture)
        && !values::request_params(db, function.definition(db))?.is_never_passed()
    {
        return None;
    }
    fixture_values::fails_where_evaluated(db, function, scope, attribute.range())
        .then_some(function)
}

/// parse `@pytest.mark.parametrize` argnames — a comma-separated string or a
/// list/tuple of string literals — into the parametrized names. `None` when
/// the argnames are not a static string literal (dynamic → not checkable).
fn parametrize_names(argnames: &ast::Expr) -> Option<Vec<Name>> {
    Some(
        parametrize_written_names(argnames)?
            .into_iter()
            .map(|(name, _)| name)
            .collect(),
    )
}

/// the names [`parametrize_names`] reads from `argnames`, each with where it is written: its own
/// text where a string of one part without escapes holds it, and the whole string otherwise
fn parametrize_written_names(argnames: &ast::Expr) -> Option<Vec<(Name, TextRange)>> {
    Some(
        parametrize_argnames(argnames)?
            .into_iter()
            .map(|written| (written.name, written.range))
            .collect(),
    )
}

/// a name `parametrize` argnames give, with where it is written
struct WrittenArgname {
    name: Name,
    /// its own text where a string of one part without escapes holds it, and the whole string
    /// otherwise
    range: TextRange,
    /// whether `range` holds the name's text and nothing else
    exact: bool,
}

/// the names [`parametrize_names`] reads from `argnames`, each with where it is written
fn parametrize_argnames(argnames: &ast::Expr) -> Option<Vec<WrittenArgname>> {
    /// the range of the text of `literal`, when each character of its value is one written there
    fn verbatim_content(literal: &ast::ExprStringLiteral) -> Option<TextRange> {
        let [part] = literal.value.as_slice() else {
            return None;
        };
        let content = ast::StringLikePart::String(part).content_range();
        (part.value.len() == content.len().to_usize()).then_some(content)
    }

    fn names_from_elements(elements: &[ast::Expr]) -> Option<Vec<WrittenArgname>> {
        elements
            .iter()
            .map(|element| {
                let literal = element.as_string_literal_expr()?;
                let value = literal.value.to_str();
                let content = verbatim_content(literal);
                Some(WrittenArgname {
                    name: Name::new(value.trim()),
                    range: content.unwrap_or(literal.range()),
                    exact: content.is_some() && value.trim().len() == value.len(),
                })
            })
            .collect()
    }

    match argnames {
        ast::Expr::StringLiteral(literal) => {
            let content = verbatim_content(literal);
            let mut start = 0;
            let mut names = Vec::new();
            for segment in literal.value.to_str().split(',') {
                let name = segment.trim();
                let name_start = start + segment.len() - segment.trim_start().len();
                start += segment.len() + 1;
                if name.is_empty() {
                    continue;
                }
                let text = content.and_then(|content| {
                    let offset = TextSize::try_from(name_start).ok()?;
                    Some(TextRange::at(content.start() + offset, name.text_len()))
                });
                names.push(WrittenArgname {
                    name: Name::new(name),
                    range: text.unwrap_or(literal.range()),
                    exact: text.is_some(),
                });
            }
            Some(names)
        }
        ast::Expr::List(list) => names_from_elements(&list.elts),
        ast::Expr::Tuple(tuple) => names_from_elements(&tuple.elts),
        _ => None,
    }
}

/// whether `file` is a module of an installed package or of the standard library, rather than
/// one of the project's own
fn is_installed(db: &dyn Db, file: ProgramFile<'_>) -> bool {
    file_to_module(db, file.resolver_file(db))
        .and_then(|module| module.search_path(db))
        .is_some_and(|search_path| {
            search_path.is_site_packages() || search_path.is_standard_library()
        })
}

/// the source extensions pytest's naming conventions apply to. a `.by` module
/// transpiles to a `.py` of the same stem, so it is collected under exactly the
/// same rules and has to be recognised here under its own name
const COLLECTED_EXTENSIONS: [&str; 2] = ["py", "by"];

/// `true` if `file` is a `conftest.py`, or a module pytest collects tests from by every
/// configuration's `python_files` (see [`collection::CollectionConventions`])
fn is_test_file(db: &dyn Db, file: ProgramFile<'_>) -> bool {
    let FilePath::System(path) = file.file(db).path(db) else {
        return false;
    };
    if path.file_stem() == Some("conftest")
        && path
            .extension()
            .is_some_and(|extension| COLLECTED_EXTENSIONS.contains(&extension))
    {
        return true;
    }
    collection::collection_conventions(db, file).collects_file(db, file)
}

/// `true` if `function` is a test at its home, which pytest fills from the fixtures: a
/// `test*`-named function at module level or in a test class of a test file pytest collects there,
/// which is not a method of a `unittest.TestCase`, or a method of a class that declares a fixture
/// (see [`collection::declared_fixture_test`])
///
/// a method pytest collects only through a class deriving from its own is not a test at home: the
/// classes that do are anywhere in the project, and what a body is typed with is read off where it
/// is written (see [`collected_role`] for the check pass's reading)
pub(in crate::types) fn is_test_function<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
) -> bool {
    let definition = function.definition(db);
    collection::home_pytest_test(db, definition)
        .is_some_and(|test| test.kind() == collection::PytestTestKind::Pytest)
        || collection::declared_fixture_test(db, definition)
}

/// `true` if the `def` `definition` declares a test pytest collects and fills from the fixtures,
/// where it is defined, through a class deriving from its own or through a test module importing
/// it, as the check pass reads collection
fn is_collected_test_definition<'db>(db: &'db dyn Db, definition: Definition<'db>) -> bool {
    match collection::pytest_test_for_binding(db, definition) {
        Some(test) => test.kind() == collection::PytestTestKind::Pytest,
        None => nodes::collected_beyond_home(db, definition),
    }
}

/// the role pytest gives `function` as the check pass and the editor read it: its role at home,
/// or a test where pytest collects it elsewhere, through a class deriving from its own or a test
/// module importing it
///
/// the readers shared by inference and the check pass ask this, which is only ever the role at
/// home for a function inference asks about: inference asks pytest only about a function its
/// role at home ([`function_framework_role`]) says pytest manages, and this reads the project
/// only for one it does not
pub(in crate::types) fn collected_role<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
) -> Option<FunctionFrameworkRole> {
    function_framework_role(db, function).or_else(|| {
        is_collected_test_definition(db, function.definition(db))
            .then_some(FunctionFrameworkRole::PytestTest)
    })
}

/// which role a reader shared by inference, the check pass and the editor asks a function for,
/// where it decides which functions it reads at all
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::types) enum RoleReading {
    /// inference's: the role at home ([`function_framework_role`])
    Home,
    /// the check pass's and the editor's ([`collected_role`])
    Collected,
}

impl RoleReading {
    fn role<'db>(
        self,
        db: &'db dyn Db,
        function: FunctionType<'db>,
    ) -> Option<FunctionFrameworkRole> {
        match self {
            Self::Home => function_framework_role(db, function),
            Self::Collected => collected_role(db, function),
        }
    }

    /// the names pytest asks the fixtures for when it calls `function`, a test or a fixture whose
    /// role this reads, or `None` when they are not known (see
    /// [`arguments::fixture_argument_names`])
    fn argument_names<'db>(
        self,
        db: &'db dyn Db,
        function: FunctionType<'db>,
    ) -> Option<&'db [Name]> {
        match self {
            Self::Home => arguments::home_fixture_argument_names(db, function),
            Self::Collected => arguments::fixture_argument_names(db, function),
        }
    }

    /// whether pytest fills the parameter `name` of `function`, a test or a fixture whose role
    /// this reads, from a fixture (see [`is_fixture_request`])
    fn is_fixture_request<'db>(
        self,
        db: &'db dyn Db,
        function: FunctionType<'db>,
        name: &Name,
    ) -> bool {
        self.argument_names(db, function)
            .unwrap_or_default()
            .contains(name)
            && !parametrized_names(db, function).may_pass(name)
    }

    /// what the request of `name` that `function` makes resolves to: at its home for inference
    /// ([`home_lookup`]), under every node that may collect it for the check pass and the editor
    /// ([`lookup_fixture`])
    fn lookup<'db>(
        self,
        db: &'db dyn Db,
        function: FunctionType<'db>,
        name: &Name,
    ) -> &'db FixtureLookup<'db> {
        match self {
            Self::Home => home_lookup(db, function, name),
            Self::Collected => lookup_fixture(db, function, name),
        }
    }
}

use ty_python_core::use_def_map;

use crate::place::definitions::DefinitionResolution;
use crate::types::{StaticClassLiteral, may_exist_at_runtime};

mod abstractness;
mod applied;
mod arguments;
mod cases;
mod chains;
mod checks;
#[cfg(test)]
mod classification;
mod closure;
mod collection;
mod completion;
mod config;
#[cfg(test)]
mod cycles;
mod failures;
mod fixture_values;
mod fixtures;
mod generated;
mod literal_requests;
mod markers;
mod marks;
mod nodes;
mod plugins;
mod project;
mod project_index;
mod renaming;
mod requesters;
mod value_names;
mod values;
mod verification;

pub use arguments::ParameterSlot;
pub(in crate::types) use arguments::requested_fixture_names;
pub use cases::TestCase;
pub(in crate::types) use chains::requests_may_be_recursive;
pub(in crate::types) use checks::report_function_checks;
pub use closure::AutouseFixture;
pub use collection::{
    CollectedTest, CollectedTestClass, PytestTest, collected_pytest_tests,
    collected_unittest_tests, pytest_tests_in_file,
};
pub use completion::{
    FixtureCompletion, FixtureStringCompletions, fixture_parameter_completions,
    fixture_string_completions,
};
pub use config::{
    NearestPytestConfiguration, PYTEST_CONFIG_FILE_NAMES, nearest_pytest_configuration,
};
pub(in crate::types) use fixture_values::{getfixturevalue_type, is_getfixturevalue};
use fixtures::Overrider;
pub use fixtures::{
    FixtureBinding, FixtureExposure, FixtureNameSource, fixture_bindings_for_parameter,
    fixture_exposures_for_definition, pytest_global_plugin_files, pytest_registered_plugin_files,
};
pub use literal_requests::{
    LiteralFixtureRequest, indirect_fixture_requests, literal_fixture_request_type,
    literal_fixture_requests, literal_fixture_string_at,
};
pub(in crate::types) use project::HomeComputation;
pub use renaming::{
    FixtureRenameConflict, ParameterRequest, fixture_rename_conflict,
    fixture_rename_conflict_in_file, parameter_request, unread_fixture_request_conflict,
};
pub use value_names::{ParametrizeMark, ParametrizedName, parametrize_mark};

/// the cases pytest makes of `test`, in the order it makes them: none for a test it does not
/// parametrize, or `None` when they are not known (see `cases::binding_cases`)
pub fn pytest_test_cases<'db>(
    db: &'db dyn Db,
    test: &CollectedTest<'db>,
) -> Option<&'db [TestCase]> {
    if test.is_unittest {
        return Some(&[]);
    }
    cases::binding_cases(db, test.binding)
}

/// a registration of a marker pytest knows for a module's sessions
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PytestMarker {
    pub name: Name,
    /// what `pytest --markers` lists of the marker after `@pytest.mark.`, as the installed
    /// pytest lists it
    pub listed: String,
    /// what the line says of the marker
    pub description: String,
    /// where the line is written: a line of the `markers` option of a configuration file, or a
    /// call of `addinivalue_line`. `None` for one an `-o` of `addopts` gives
    pub site: Option<(File, TextRange)>,
}

/// every registration of a marker a run of `file` itself registers that is read (see
/// `markers::marker_registry`), in no particular order. a marker may be registered more than once
pub fn pytest_markers<'db>(db: &'db dyn Db, file: ProgramFile<'db>) -> Vec<PytestMarker> {
    // pytest 9.2 strips what follows a marker's name as it lists it
    let strips = fixtures::installed_pytest_version(db, file.program(db))
        .is_none_or(|version| version.is_at_least(9, 2));
    markers::marker_registry(db, file)
        .offered()
        .iter()
        .map(|marker| PytestMarker {
            name: marker.name.clone(),
            listed: marker.listed(strips),
            description: marker.description().to_owned(),
            site: marker.site,
        })
        .collect()
}

/// whether `ty` is pytest's `MarkGenerator`, the type of `pytest.mark`, whose attributes are marks
pub fn is_pytest_mark_generator<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> bool {
    is_mark_generator(db, env, ty)
}

/// an error pytest raises collecting a test module, which the checker proves before anything runs
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PytestCollectionError {
    /// the names of the classes, outermost first, down to the class whose collection fails, empty
    /// when the module's does
    pub classes: Vec<String>,
    pub message: String,
    /// where in the module's file what pytest fails is written, when it is written there
    pub range: Option<TextRange>,
}

/// the errors pytest certainly raises collecting `file` (see `failures::certain_failures`): one of
/// the module, which fails its whole collection, or else one of each class whose collection fails
/// and that is not collected in a class that fails, in the order pytest collects them
pub fn pytest_collection_errors<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
) -> Vec<PytestCollectionError> {
    if !collection::is_pytest_test_file(db, file) {
        return Vec::new();
    }
    let failures = failures::certain_failures(db, file);
    let error = |classes: &[Name], failure: &failures::Failure<'db>| PytestCollectionError {
        classes: classes.iter().map(ToString::to_string).collect(),
        message: failure.message.to_string(),
        range: (failure.file == file).then_some(failure.range),
    };
    if let Some(failure) = failures.import.first() {
        return vec![error(&[], failure)];
    }
    if let Some(failure) = failures
        .tests
        .iter()
        .flat_map(|test| &test.failures)
        .find(|failure| failure.at_import)
    {
        return vec![error(&[], failure)];
    }
    if let Some(failure) = failures
        .tests
        .iter()
        .filter(|test| test.classes.is_empty())
        .find_map(|test| test.failures.first())
    {
        return vec![error(&[], failure)];
    }
    let mut failed: Vec<(&[Name], &failures::Failure<'db>)> = Vec::new();
    for test in &failures.tests {
        let Some(failure) = test.failures.first() else {
            continue;
        };
        if failed
            .iter()
            .any(|(classes, _)| test.classes.starts_with(classes))
        {
            continue;
        }
        // a class collected in this one is never collected once this one fails
        failed.retain(|(classes, _)| !classes.starts_with(&test.classes));
        failed.push((&test.classes, failure));
    }
    failed
        .into_iter()
        .map(|(classes, failure)| error(classes, failure))
        .collect()
}

/// whether a run of pytest given no path, from `invocation`, may collect the test module `file`:
/// `testpaths`, which it uses when `invocation` is its configuration's directory, and the
/// positional arguments of `addopts` say where it looks, `norecursedirs` which directories it
/// leaves out as it looks there, and `collect_ignore`, `collect_ignore_glob`, `--ignore` and
/// `--ignore-glob` what it leaves out. a run given the module's path collects it whatever these
/// say
pub fn pytest_run_may_collect<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    invocation: &SystemPath,
) -> bool {
    nodes::run_may_collect(db, file, invocation)
}

/// a test an error is raised for, by its function and the names of its classes
type RaisedFor<'a, 'db> = (Definition<'db>, &'a [Name]);

/// reports in `file` what pytest certainly raises collecting it, or importing it, as
/// `invalid-parametrize` or `marked-fixture` (see `failures::certain_failures`), and what it raises
/// collecting another module of a mark written in `file`, of a test or class `file` defines that the
/// other module collects, but for an argument the signature of the call that gives it refuses, which
/// the checker reports as the call's error. an error of a mark is reported once, at the mark,
/// whichever tests it is raised for
pub(in crate::types) fn report_collection_failures(
    db: &dyn Db,
    file: ProgramFile<'_>,
    diagnostics: &mut TypeCheckDiagnostics,
) {
    let failures = failures::certain_failures(db, file);
    // what the modules that collect a test defined here raise of a mark written here
    let elsewhere: Vec<failures::CertainFailures<'_, '_>> =
        if fixtures::installed_pytest_version(db, file.program(db)).is_some() {
            nodes::collected_elsewhere(db, file.program(db))
                .get(&file)
                .into_iter()
                .flatten()
                .map(|module| failures::certain_failures(db, *module))
                .collect()
        } else {
            Vec::new()
        };
    // each error once, with the tests it is raised for, by their functions and classes
    let mut reported: Vec<(&failures::Failure<'_>, Vec<RaisedFor<'_, '_>>)> = Vec::new();
    let raised = failures
        .import
        .iter()
        .map(|failure| (*failure, None))
        .chain(
            std::iter::once(&failures)
                .chain(&elsewhere)
                .flat_map(|failures| &failures.tests)
                .flat_map(|test| {
                    test.failures
                        .iter()
                        .map(move |failure| (failure, Some((test.test, &*test.classes))))
                }),
        );
    for (failure, test) in raised {
        if failure.kind == failures::FailureKind::Signature || failure.file != file {
            continue;
        }
        let same = reported.iter().position(|(seen, _)| {
            seen.range == failure.range
                && match (&seen.group, &failure.group) {
                    (Some(seen), Some(group)) => seen == group,
                    (None, None) => seen.message == failure.message,
                    _ => false,
                }
        });
        let index = same.unwrap_or_else(|| {
            reported.push((failure, Vec::new()));
            reported.len() - 1
        });
        if let Some(test) = test
            && let Some((_, tests)) = reported.get_mut(index)
            && !tests.contains(&test)
        {
            tests.push(test);
        }
    }
    if reported.is_empty() {
        return;
    }
    let env = ProgramEnvironment::from_file(file);
    let parsed = parsed_module(db, file.python_file(db)).load(db);
    let context = InferContext::new(
        db,
        &env,
        global_scope(db, file),
        file.file(db),
        file,
        &parsed,
    );
    for (failure, tests) in reported {
        let lint = match failure.kind {
            failures::FailureKind::MarkedFixture => &MARKED_FIXTURE,
            failures::FailureKind::UnknownMark => &UNKNOWN_MARK,
            failures::FailureKind::Parametrize | failures::FailureKind::Signature => {
                &INVALID_PARAMETRIZE
            }
        };
        // a test is collected only from code that runs, which ty may take for unreachable
        let Some(builder) = context.report_lint_in_any_code(lint, failure.range) else {
            continue;
        };
        let mut diagnostic = builder.into_diagnostic(&*failure.message);
        match tests.len() {
            0 | 1 => {}
            2 => {
                diagnostic.info("pytest raises it for 1 other test the mark is applied to");
            }
            count => {
                diagnostic.info(format_args!(
                    "pytest raises it for {} other tests the mark is applied to",
                    count - 1
                ));
            }
        }
    }
    diagnostics.extend(&context.finish().diagnostics);
}

/// reports in `file` each string of a `usefixtures` mark that names a fixture pytest finds none of
/// for a test the mark applies to, as `unknown-fixture` (see
/// [`literal_requests::unknown_fixture_strings`])
pub(in crate::types) fn report_unknown_fixture_strings(
    db: &dyn Db,
    file: ProgramFile<'_>,
    diagnostics: &mut TypeCheckDiagnostics,
) {
    let unknown = literal_requests::unknown_fixture_strings(db, file);
    if unknown.is_empty() {
        return;
    }
    let env = ProgramEnvironment::from_file(file);
    let parsed = parsed_module(db, file.python_file(db)).load(db);
    let context = InferContext::new(
        db,
        &env,
        global_scope(db, file),
        file.file(db),
        file,
        &parsed,
    );
    for string in unknown {
        let missing = match &string.missing_under {
            None => UnknownFixture::Anywhere,
            Some(node) => match node_id(db, node) {
                Some((id, binding)) => UnknownFixture::Under(id, binding),
                None => continue,
            },
        };
        // a test is collected only from code that runs, which ty may take for unreachable
        if let Some(builder) = context.report_lint_in_any_code(&UNKNOWN_FIXTURE, string.range) {
            report_unknown_fixture(db, builder, &string.name, missing);
        }
    }
    diagnostics.extend(&context.finish().diagnostics);
}

/// reports in `file` each write a hook of the project's sessions makes to the options pytest
/// collects tests by that is not read, as `unreadable-naming-pattern` (see
/// [`nodes::naming_widening`])
pub(in crate::types) fn report_unread_naming_patterns(
    db: &dyn Db,
    file: ProgramFile<'_>,
    diagnostics: &mut TypeCheckDiagnostics,
) {
    let program = file.program(db);
    if !db.should_check_file(file.file(db)) || !nodes::pytest_is_installed(db, program) {
        return;
    }
    let unread: Vec<_> = nodes::naming_widening(db, program)
        .unread
        .iter()
        .filter(|write| write.file == file)
        .collect();
    if unread.is_empty() {
        return;
    }
    let env = ProgramEnvironment::from_file(file);
    let parsed = parsed_module(db, file.python_file(db)).load(db);
    let context = InferContext::new(
        db,
        &env,
        global_scope(db, file),
        file.file(db),
        file,
        &parsed,
    );
    for write in unread {
        // a hook runs code ty may take for unreachable
        let Some(builder) =
            context.report_lint_in_any_code(&UNREADABLE_NAMING_PATTERN, write.range)
        else {
            continue;
        };
        let message = match &write.unread {
            collection::UnreadNaming::Line(Some(option)) => {
                format!("The pattern this adds to `{}` is not read", option.name())
            }
            collection::UnreadNaming::Line(None) => {
                "This may add a pattern to a naming option, which is not read".to_owned()
            }
            collection::UnreadNaming::List(Some(option)) => {
                format!("The `{}` patterns this returns may be added to", option.name())
            }
            collection::UnreadNaming::List(None) => {
                "The list this returns may hold the patterns of a naming option, and may be added to"
                    .to_owned()
            }
            collection::UnreadNaming::Method => {
                "A method that adds to the naming options is read other than to call it"
                    .to_owned()
            }
            collection::UnreadNaming::ConfigAttribute => {
                "This use of the configuration may change the naming options".to_owned()
            }
            collection::UnreadNaming::Hook => {
                "This hook is not read, and may add patterns to the naming options".to_owned()
            }
            collection::UnreadNaming::PluginClass => {
                "This plugin's hooks are not known, and may add patterns to the naming options"
                    .to_owned()
            }
            collection::UnreadNaming::Plugin => {
                "The plugin registered here is not read, and may add patterns to the naming options"
                    .to_owned()
            }
            collection::UnreadNaming::Call => {
                "The function called here adds patterns to the naming options that are not read"
                    .to_owned()
            }
            collection::UnreadNaming::Conditional => {
                "This may not run each time the hook does, so it adds no pattern".to_owned()
            }
            collection::UnreadNaming::Receiver => {
                "This may not be called on the configuration, so it adds no pattern".to_owned()
            }
            collection::UnreadNaming::OneOf => {
                "This passes one of several literals, so it adds no pattern".to_owned()
            }
            collection::UnreadNaming::Callee => {
                "The function called here may be another, so this adds no pattern".to_owned()
            }
            collection::UnreadNaming::Binding(Some(hook)) => {
                format!("pytest may not read `{hook}` from this binding, so it adds no pattern")
            }
            collection::UnreadNaming::Binding(None) => {
                "pytest may not read the hook from this binding, so it adds no pattern".to_owned()
            }
            collection::UnreadNaming::Registration => {
                "This may not register the plugin on every run, so its hooks add no pattern"
                    .to_owned()
            }
            collection::UnreadNaming::AfterCollection(Some(hook)) => {
                format!("pytest may not call `{hook}` before it collects, so this adds no pattern")
            }
            collection::UnreadNaming::AfterCollection(None) => {
                "pytest may not call this hook before it collects, so this adds no pattern"
                    .to_owned()
            }
        };
        let info = match write.unread {
            collection::UnreadNaming::AfterCollection(_) => {
                "only a hook pytest calls as it registers a plugin, such as `pytest_configure`, is known to run before it collects"
            }
            collection::UnreadNaming::Conditional => {
                "a pattern is added only by a call made on every way through the hook: not by one inside an `if`, a `try`, a `with` or a loop that may not run once for each of its values, after a `return`, or in a generator"
            }
            collection::UnreadNaming::Registration => {
                "a plugin's hooks add patterns only where every run registers it: by a call made on every way through a hook, or by a `pytest_plugins` its module binds once and for all"
            }
            collection::UnreadNaming::Receiver => {
                "a pattern is added only through what is the configuration: a value whose type is pytest's `Config`, or a parameter every call passes it to"
            }
            collection::UnreadNaming::OneOf => {
                "a run passes one of the literals an argument's type may be; only a `for` over a display of literals passes each of them"
            }
            collection::UnreadNaming::Callee | collection::UnreadNaming::Binding(_) => {
                "a pattern is added only through a name bound once and for all: by a statement at the top of its module, class or function, outside any `if`, `try`, loop or `with`, with nothing binding or deleting the name after it"
            }
            collection::UnreadNaming::Line(_)
            | collection::UnreadNaming::List(_)
            | collection::UnreadNaming::Method
            | collection::UnreadNaming::ConfigAttribute
            | collection::UnreadNaming::Hook
            | collection::UnreadNaming::PluginClass
            | collection::UnreadNaming::Plugin
            | collection::UnreadNaming::Call => {
                "pytest may collect tests by such a pattern, and what it passes them is not checked"
            }
        };
        let mut diagnostic = builder.into_diagnostic(message);
        diagnostic.info(info);
    }
    diagnostics.extend(&context.finish().diagnostics);
}

/// reports in `file` each request a fixture makes that leads back to it, as
/// `cyclic-fixture-dependency` (see [`chains::recursive_request`]). the requests are read once the
/// file is inferred, as reading them infers every fixture the tests that may use the fixture may
/// set up, which may be inferring the very fixture that asks
pub(in crate::types) fn report_fixture_cycles(
    db: &dyn Db,
    file: ProgramFile<'_>,
    diagnostics: &mut TypeCheckDiagnostics,
) {
    struct Functions<'ast> {
        found: Vec<&'ast ast::StmtFunctionDef>,
    }

    impl<'ast> StatementVisitor<'ast> for Functions<'ast> {
        fn visit_stmt(&mut self, statement: &'ast ast::Stmt) {
            if let ast::Stmt::FunctionDef(function) = statement {
                self.found.push(function);
            }
            walk_stmt(self, statement);
        }
    }

    if !is_test_file(db, file) || is_installed(db, file) {
        return;
    }
    let parsed = parsed_module(db, file.python_file(db)).load(db);
    let mut functions = Functions { found: Vec::new() };
    functions.visit_body(parsed.suite());
    if functions.found.is_empty() {
        return;
    }
    let index = semantic_index(db, file);
    let env = ProgramEnvironment::from_file(file);
    let context = InferContext::new(
        db,
        &env,
        global_scope(db, file),
        file.file(db),
        file,
        &parsed,
    );
    for node in functions.found {
        let definition = index.expect_single_definition(db, node);
        let Some(function) = infer_definition_types(db, definition).function_type(definition)
        else {
            continue;
        };
        if function_framework_role(db, function) != Some(FunctionFrameworkRole::PytestFixture) {
            continue;
        }
        let callable = function.signature(db);
        let Some(signature) = callable.iter().last() else {
            continue;
        };
        for parameter in signature.parameters() {
            if parameter.is_variadic() || parameter.is_keyword_variadic() {
                continue;
            }
            let Some(name) = parameter.name() else {
                continue;
            };
            if parametrized_values(db, function, name).is_some()
                || !is_fixture_request(db, function, name)
            {
                continue;
            }
            let Some(range) = parameter
                .definition()
                .map(|definition| definition.focus_range(db, &parsed).range())
            else {
                continue;
            };
            let Some(cycle) = chains::recursive_request(db, function, name) else {
                continue;
            };
            // a fixture is found only through bindings that may run, which ty may take for
            // unreachable
            let Some(builder) = context.report_lint_in_any_code(&CYCLIC_FIXTURE_DEPENDENCY, range)
            else {
                continue;
            };
            let mut diagnostic = match &*cycle {
                [own, again] if own == again => builder.into_diagnostic(format_args!(
                    "Fixture `{own}` requests itself, with no fixture of that name further out \
                     for it to override",
                )),
                [own, requested, own_again] if own == own_again => {
                    builder.into_diagnostic(format_args!(
                        "Fixture `{own}` requests `{requested}`, which requests `{own}` in turn",
                    ))
                }
                [own, requested, ..] => builder.into_diagnostic(format_args!(
                    "Fixture `{own}` requests `{requested}`, which leads back to `{own}`",
                )),
                _ => continue,
            };
            if cycle.len() > 3 {
                diagnostic.info(format_args!("the requests run {}", cycle_text(&cycle)));
            }
            diagnostic.info(
                "pytest fails every test that uses the fixture with a recursive dependency error",
            );
        }
    }
    diagnostics.extend(&context.finish().diagnostics);
}

/// the fixtures a cycle of requests runs through, `a` -> `b` -> `a`, with the middle of a long one
/// left out
fn cycle_text(cycle: &[Name]) -> String {
    const SHOWN_AT_EACH_END: usize = 3;
    let quoted = |names: &[Name]| {
        names
            .iter()
            .map(|name| format!("`{name}`"))
            .collect::<Vec<_>>()
            .join(" -> ")
    };
    if cycle.len() <= 2 * SHOWN_AT_EACH_END + 1 {
        return quoted(cycle);
    }
    format!(
        "{} -> ... {} more ... -> {}",
        quoted(&cycle[..SHOWN_AT_EACH_END]),
        cycle.len() - 2 * SHOWN_AT_EACH_END,
        quoted(&cycle[cycle.len() - SHOWN_AT_EACH_END..]),
    )
}

/// where pytest finds no fixture of a name a test asks for
pub(in crate::types) enum UnknownFixture<'db> {
    /// under no node it collects the test under
    Anywhere,
    /// under the node of this id, the binding it finds the innermost class through with it, though
    /// it finds one under another node
    Under(String, Option<Definition<'db>>),
    /// it finds one that declares `params`, which it gives one only for a test that parametrizes
    /// it, and the test does not ask for it before it runs
    NoParameter,
}

/// whether the marks of `test` collected under `node` may come from what [`parametrized_names`]
/// does not read: a decorator other than a mark that may give it marks (see
/// [`decorators_may_add_marks`]), or code of the bodies that bind the test or its classes that
/// marks them (see [`failures::marks_may_be_changed`]). what a `pytest_generate_tests` hook may
/// pass is read apart (see [`lookup_in_scopes`])
fn marks_may_be_unread<'db>(
    db: &'db dyn Db,
    node: &nodes::CollectionNode<'db>,
    test: Definition<'db>,
) -> bool {
    decorators_may_add_marks(db, test) || failures::marks_may_be_changed(db, node, test)
}

/// whether a decorator of the function `test` defines that is not a mark may give it marks: what
/// the function it resolves to gives what it decorates is read (see
/// [`applied::decorator_applied`]), and a decorator that gives back what it decorates and marks
/// nothing gives none
fn decorators_may_add_marks<'db>(db: &'db dyn Db, test: Definition<'db>) -> bool {
    let DefinitionKind::Function(function) = test.kind(db) else {
        return true;
    };
    let env = ProgramEnvironment::from_file(test.program_file(db));
    let module = parsed_module(db, test.python_file(db)).load(db);
    function
        .node(&module)
        .decorator_list
        .iter()
        .any(|decorator| {
            !is_mark(db, &env, test, decorator)
                && applied::decorator_applied(db, &env, test, &decorator.expression)
                    .names()
                    .is_none_or(|names| !names.is_empty())
        })
}

/// whether pytest may expect `test`, collected under `node`, to fail, which it reports as an
/// expected failure rather than an error: an `xfail` mark may apply to it, or its marks are not all
/// read (see [`nodes::test_applied_marks`])
fn may_be_xfailed<'db>(
    db: &'db dyn Db,
    node: &nodes::CollectionNode<'db>,
    test: Definition<'db>,
) -> bool {
    nodes::test_applied_marks(db, node, test)
        .names()
        .is_none_or(|names| names.iter().any(|name| name == "xfail"))
}

/// whether a mark of `function`, a test, may pass a parameter of it that [`parametrized_names`]
/// does not read: one a decorator other than a mark gives it (see [`decorators_may_add_marks`]), or
/// one the bodies that bind the test or its classes give them, under a node pytest collects it
/// under
pub(in crate::types) fn test_marks_may_be_unread<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
) -> bool {
    let test = function.definition(db);
    collected_role(db, function) == Some(FunctionFrameworkRole::PytestTest)
        && nodes::test_nodes(db, test)
            .iter()
            .any(|(node, _)| marks_may_be_unread(db, node, test))
}

/// what `builder` reports of a request of `name`, a fixture pytest finds none of
pub(in crate::types) fn report_unknown_fixture<'db>(
    db: &'db dyn Db,
    builder: LintDiagnosticGuardBuilder<'db, '_>,
    name: &Name,
    missing: UnknownFixture<'db>,
) {
    match missing {
        UnknownFixture::Anywhere => {
            builder.into_diagnostic(format_args!("No fixture named `{name}` is defined"));
        }
        UnknownFixture::Under(node, class) => {
            let mut diagnostic = builder.into_diagnostic(format_args!(
                "No fixture named `{name}` is defined for the test collected under `{node}`"
            ));
            if let Some(binding) = class {
                let binding_module =
                    parsed_module(db, binding.program_file(db).python_file(db)).load(db);
                diagnostic.annotate(
                    Annotation::secondary(Span::from(binding.focus_range(db, &binding_module)))
                        .message("pytest collects the test through this name"),
                );
            }
        }
        UnknownFixture::NoParameter => {
            let mut diagnostic = builder.into_diagnostic(format_args!(
                "Fixture `{name}` declares `params`, but the test does not parametrize it"
            ));
            diagnostic.info(
                "pytest gives a fixture with `params` a parameter only for a test that asks for it before it runs",
            );
        }
    }
}

/// the autouse fixtures pytest sets up for each test it collects from `file`, by the binding the
/// test is collected through, in source order. a test whose autouse fixtures cannot be known is
/// left out, and so is one that has none
pub fn autouse_fixtures_of_tests<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
) -> Vec<(Definition<'db>, &'db [AutouseFixture<'db>])> {
    pytest_tests_in_file(db, file)
        .iter()
        .filter_map(|test| {
            let function = test.function();
            let function =
                crate::types::infer_definition_types(db, function).function_type(function)?;
            let fixtures = closure::test_autouse_fixtures(db, function)?;
            (!fixtures.is_empty()).then_some((test.binding(), fixtures))
        })
        .collect()
}

/// whether `definition` declares a fixture pytest certainly asks for on behalf of every test it
/// serves, as `@pytest.fixture(autouse=True)` does
pub fn is_autouse_fixture<'db>(db: &'db dyn Db, definition: Definition<'db>) -> bool {
    fixtures::fixture_declaration(db, definition)
        .as_ref()
        .is_some_and(|declaration| declaration.autouse() == fixtures::Autouse::Yes)
}

/// whether pytest runs what `definition` declares itself, rather than through what uses it: a
/// function it collects as a test, where it is defined or through a class deriving from the class
/// it is defined in, and a class it collects tests under
pub fn is_collected_by_pytest<'db>(db: &'db dyn Db, definition: Definition<'db>) -> bool {
    match definition.kind(db) {
        DefinitionKind::Function(_) => is_collected_test_definition(db, definition),
        DefinitionKind::Class(_) => nodes::collects_class(db, definition),
        _ => false,
    }
}

/// Widens `*args` to accept strings for the affected versions of pytest's `LocalPath.join`.
///
/// TODO: Remove this workaround once all supported pytest versions include
/// `str` in the `LocalPath.join` annotation. See <https://github.com/pytest-dev/pytest/pull/15618>.
pub(crate) fn patch_local_path_join<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
    function: FunctionType<'db>,
) -> FunctionType<'db> {
    // Widening one overload could shadow another that already accepts strings, so only
    // patch methods with a single signature.
    let [signature] = function.signature(db).overloads.as_slice() else {
        return function;
    };

    // Restrict the patch to a `join` defined in the class itself.
    if signature
        .definition()
        .is_none_or(|definition| definition.scope(db) != class.body_scope(db))
    {
        return function;
    }

    let env = ProgramEnvironment::from_file(function.program_file(db));

    function.map_signatures(db, |signature| {
        signature.map_variadic_types(|ty| local_path_join_args_type(db, &env, ty))
    })
}

fn local_path_join_args_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    annotated_type: Type<'db>,
) -> Option<Type<'db>> {
    let protocol = annotated_type.as_protocol_instance()?.class_origin(db)?;
    let path_like = known_module_symbol(db, env, KnownModule::Os, "PathLike")
        .ignore_possibly_undefined()?
        .as_class_literal()?;
    let str_ty = KnownClass::Str.to_instance(db, env);

    // Only widen the annotation if it is exactly `os.PathLike[str]`.
    if protocol.class_literal(db) != path_like || protocol.specialization(db)?.types(db) != [str_ty]
    {
        return None;
    }

    Some(UnionType::from_two_elements(
        db,
        env,
        str_ty,
        annotated_type,
    ))
}

/// Returns whether `definition` remains bound in its defining scope and may exist at runtime.
fn is_available_definition<'db>(db: &'db dyn Db, definition: Definition<'db>) -> bool {
    let resolution = DefinitionResolution::from_bindings(
        db,
        use_def_map(db, definition.scope(db)).end_of_scope_bindings(definition.place(db)),
    );
    resolution.definitions().contains(&definition) && may_exist_at_runtime(db, definition)
}

/// [`is_available_definition`], with every call before `definition` taken to return: whether a
/// call ends its scope is never asked, which would infer the body of the function it calls
pub(super) fn is_available_at_home<'db>(db: &'db dyn Db, definition: Definition<'db>) -> bool {
    let scope = definition.scope(db);
    let resolution = DefinitionResolution::from_bindings_assuming_calls_return(
        db,
        &ProgramEnvironment::from_scope(scope),
        use_def_map(db, scope).end_of_scope_bindings(definition.place(db)),
    );
    resolution.definitions().contains(&definition) && may_exist_at_runtime(db, definition)
}
