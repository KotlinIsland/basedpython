//! the cases pytest makes of a parametrized test, each with the id it gives it
//!
//! pytest calls `pytest_generate_tests` for each test function it collects. its own
//! implementations parametrize the test once for each fixture it uses that has `params`, then once
//! for each `parametrize` mark it carries, and each parametrization multiplies the cases made so
//! far by its parameter sets (`Metafunc.parametrize`). a case's id joins the ids its parameter sets
//! get with `-`, and pytest names the case `test_x[<id>]`
//!
//! the marks are read in the order `iter_markers` gives them: the function's, the decorator nearest
//! the `def` first, then those of each class the test is collected under, innermost first, and last
//! the module's `pytestmark`. a class carries its bases' marks before its own (`get_unpacked_marks`),
//! and its own are its body's `pytestmark` followed by its decorators, nearest first. a mark is
//! read by resolution (see [`super::marks`]), wherever it is held
//!
//! a parameter set's id is the one `pytest.param(..., id=...)` gives it, else the one `ids=` gives
//! it, else one made of its values: a string or bytes, escaped to ascii, a number, `None` or a
//! bool as `str` spells it, an enum member as `str` spells it, and the `__name__` of a class or
//! function, while a value that is none of these, and has no `__name__`, is named by its argument
//! and the set's index (`IdMaker`). ids a parametrization gives twice are told apart with numbers
//! (`make_unique_parameterset_ids`). this is pytest 9.1 and later's id making, and the
//! configuration options it reads are read too
//!
//! an id is made only of a value the checker computes from the expression that writes it (see
//! [`Reader::evaluates`]), as the type of any other expression may not be what it holds when
//! pytest runs
//!
//! the cases are not known, and none are given, when anything may add cases, change their ids or
//! their order, or fail the test's collection: a `pytest_generate_tests` hook of a plugin other
//! than the pytest-asyncio releases whose hook is read (see [`AsyncioCases`]), a
//! `conftest.py`, the module or the class, a `pytest_make_parametrize_id` hook, a decorator other
//! than a mark that may give the test marks, a `pytestmark` that is not read, `ids` given by a
//! callable or anything but a list, parameter sets or values that are not read, marks on a
//! parameter set that are not read or hold `usefixtures`, a parametrization of a wider scope than
//! the function, whose cases pytest reorders across tests (`reorder_items`), more than one fixture
//! with `params`, or an installed pytest older than 9.1

use std::fmt::Write;

use ruff_db::parsed::{ParsedModuleRef, parsed_module};
use ruff_python_ast::name::Name;
use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{self as ast, HasNodeIndex, NodeIndex};
use ruff_text_size::{Ranged, TextRange};
use rustc_hash::{FxHashMap, FxHashSet};
use sha2::{Digest, Sha256};
use ty_module_resolver::KnownModule;
use ty_python_core::definition::{Definition, DefinitionKind, DefinitionState};
use ty_python_core::scope::{NodeWithScopeKind, NodeWithScopeRef, ScopeId};
use ty_python_core::symbol::Symbol;
use ty_python_core::{Program, ProgramFile};
use ty_python_core::{global_scope, place_table, semantic_index, use_def_map};

use super::arguments::{decorators_may_mark, fixture_argument_names};
use super::closure::fixture_closure;
use super::collection::{PytestTestKind, pytest_test_for_binding};
use super::config::{IdOptions, LongStringIds};
use super::fixtures::{enclosing_classes, installed_pytest_version};
use super::generated::{class_hook_effects, function_name_attribute, module_hook_effects};
use super::marks::{self, MarkArguments, MarkReading};
use super::nodes::{
    CollectionNode, collected_conftests, collected_test_modules, module_collection,
    test_applied_marks, test_nodes,
};
use super::plugins::{
    AsyncioCases, CASE_HOOKS, LOOP_FACTORIES_HOOK, PluginScope, SessionPlugins, assigned_value,
    implements_hook, session_plugins,
};
use super::{
    FixtureLookup, Indirect, decorator_expression_type, is_known_module_symbol,
    lists_may_be_mutated, lookup_fixture, may_be_mark_decorator,
};
use crate::Db;
use crate::place::known_module_symbol;
use crate::types::function::KnownFunction;
use crate::types::infer::{function_known_decorators, original_class_type};
use crate::types::literal::LiteralValueTypeKind;
use crate::types::{
    ClassBase, ClassLiteral, FunctionType, KnownClass, ProgramEnvironment, Type,
    infer_definition_types,
};

/// a case pytest makes of a parametrized test
#[derive(Debug, Clone, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub struct TestCase {
    /// what pytest writes between the brackets of the case's name, `None` when each of its
    /// parameter sets hides its id, which names the case as the test is named
    pub id: Option<Box<str>>,
    /// the parameter set the case comes from, where it comes from one alone, written in the file
    /// of the test's binding
    pub range: Option<TextRange>,
}

/// the cases pytest makes of the test `binding` binds, in the order it makes them: none for a test
/// it does not parametrize, or `None` when they are not known (see the module docs)
pub(super) fn binding_cases<'db>(
    db: &'db dyn Db,
    binding: Definition<'db>,
) -> Option<&'db [TestCase]> {
    super::project::assert_outside_home("pytest::cases::binding_cases");
    binding_cases_query(db, binding)
}

/// see [`binding_cases`]
#[salsa::tracked(returns(as_deref), heap_size = ruff_memory_usage::heap_size)]
fn binding_cases_query<'db>(db: &'db dyn Db, binding: Definition<'db>) -> Option<Box<[TestCase]>> {
    let test = pytest_test_for_binding(db, binding)?;
    // pytest's unittest support runs a `TestCase` method as it is
    if test.kind() != PytestTestKind::Pytest {
        return Some(Box::default());
    }
    let module = binding.program_file(db);
    let version = installed_pytest_version(db, module.program(db))?;
    if !version.is_at_least(9, 1)
        || *import_may_fail_parameter_marks(db, module)
        || !asyncio_leaves_cases(db, test.function())
    {
        return None;
    }
    let function = infer_definition_types(db, test.function()).function_type(test.function())?;
    let classes: Vec<Definition<'db>> = enclosing_classes(db, binding).collect();
    let options = case_options(db, module, classes.first().copied())?;

    let reader = Reader {
        db,
        env: ProgramEnvironment::from_file(module),
        file: module,
        function: Some(function),
        options: &options,
        long_strings: if version.is_at_least(9, 2) {
            LongStrings::ByOption
        } else {
            LongStrings::Kept
        },
    };
    let marks = reader.marks(test.function(), &classes)?;
    let closure = fixture_closure(db, function)?;
    let mut marked: FxHashSet<&Name> = FxHashSet::default();
    for parametrization in &marks {
        for name in &parametrization.names {
            // pytest fails a name the test does not use, and one parametrized twice
            if !closure.contains(name) || !marked.insert(name) {
                return None;
            }
        }
    }
    let fixture = match reader.fixture_parametrization(closure, &marked)? {
        FixtureParams::Parametrized(parametrization) => Some(parametrization),
        FixtureParams::Unparametrized => None,
    };

    let parametrizations: Vec<&Parametrization> = fixture.iter().chain(&marks).collect();
    if parametrizations.is_empty() {
        return Some(Box::default());
    }
    let ranged = match parametrizations.as_slice() {
        [only] => Some(*only),
        _ => None,
    };
    let mut calls: Vec<Vec<usize>> = vec![Vec::new()];
    for parametrization in &parametrizations {
        calls = calls
            .into_iter()
            .flat_map(|call| {
                (0..parametrization.sets.len()).map(move |set| {
                    let mut call = call.clone();
                    call.push(set);
                    call
                })
            })
            .collect();
    }
    Some(
        calls
            .into_iter()
            .map(|call| {
                let ids: Vec<&str> = call
                    .iter()
                    .zip(&parametrizations)
                    .filter_map(
                        |(set, parametrization)| match &parametrization.sets[*set].id {
                            SetId::Id(id) => Some(id.as_str()),
                            SetId::Hidden => None,
                        },
                    )
                    .collect();
                TestCase {
                    id: (!ids.is_empty()).then(|| ids.join("-").into_boxed_str()),
                    range: ranged
                        .and_then(|parametrization| parametrization.sets[*call.first()?].range),
                }
            })
            .collect(),
    )
}

/// the options that decide the ids of the cases of a test collected from `module`, the same for
/// every session that may run it, or `None` when a hook of the session, the module or the class
/// `class` may parametrize the test or give its cases ids, or the sessions differ
pub(super) fn case_options<'db>(
    db: &'db dyn Db,
    module: ProgramFile<'db>,
    class: Option<Definition<'db>>,
) -> Option<IdOptions> {
    if module_hook_effects(db, module).is_some() {
        return None;
    }
    if let Some(class) = class
        && class_hook_effects(db, original_class_type(db, class)?).is_some()
    {
        return None;
    }
    if session_may_change_cases(db, module.program(db)) {
        return None;
    }
    let mut options: Option<&IdOptions> = None;
    // the cases are read for pytest 9.1 and later
    for session in session_plugins(db, module)
        .iter()
        .filter(|session| !session.is_before_pytest_9())
    {
        if session.unreadable().is_some() || session.has_case_hooks() || session.asyncio_aborts() {
            return None;
        }
        // pytest calls `pytest_generate_tests` through the hooks of the module's own path
        // (`Node.ihook`), which leave out every `conftest.py` that does not serve its directory
        if session.conftests().iter().any(|conftest| {
            CASE_HOOKS
                .iter()
                .any(|hook| implements_hook(db, PluginScope::Module(*conftest), hook))
        }) {
            return None;
        }
        let session_options = session.id_options()?;
        match options {
            Some(options) if options != session_options => return None,
            _ => options = Some(session_options),
        }
    }
    options.cloned()
}

/// whether a hook a session may call for every test module it collects may parametrize a test or
/// give its cases ids: a `pytest_make_parametrize_id` of any `conftest.py` it may load, which
/// pytest calls through the configuration (`config.hook`) whatever directory the conftest serves,
/// or either hook of a plugin any module or conftest it may collect registers, as the hooks of a
/// plugin are called for every module collected once it is registered
pub(super) fn session_may_change_cases<'db>(db: &'db dyn Db, program: Program<'db>) -> bool {
    super::project::assert_outside_home("pytest::cases::session_may_change_cases");
    *session_may_change_cases_query(db, program)
}

/// see [`session_may_change_cases`]
#[salsa::tracked]
fn session_may_change_cases_query<'db>(db: &'db dyn Db, program: Program<'db>) -> bool {
    let conftests = collected_conftests(db, program);
    if conftests.iter().any(|conftest| {
        implements_hook(
            db,
            PluginScope::Module(*conftest),
            "pytest_make_parametrize_id",
        )
    }) {
        return true;
    }
    collected_test_modules(db, program)
        .iter()
        .chain(conftests)
        .any(|file| {
            session_plugins(db, *file)
                .iter()
                .any(|session| session.unreadable().is_some() || session.has_case_hooks())
        })
}

/// whether pytest-asyncio's `pytest_generate_tests` hook leaves the cases of the test `function`
/// defines alone under every node that collects it (see [`AsyncioCases`]): it fails the collection
/// of none of their modules, and parametrizes the test in no session that may run one
fn asyncio_leaves_cases<'db>(db: &'db dyn Db, function: Definition<'db>) -> bool {
    let is_async = may_be_coroutine_test(db, function);
    test_nodes(db, function).iter().all(|(node, _)| {
        !asyncio_may_fail_collection(db, node.module)
            && (!is_async
                || session_plugins(db, node.module)
                    .iter()
                    .filter(|session| !session.is_before_pytest_9())
                    .all(|session| match session.asyncio_cases() {
                        AsyncioCases::None => true,
                        AsyncioCases::Marked if !may_have_asyncio_mark(db, node, function) => true,
                        AsyncioCases::Marked | AsyncioCases::All => {
                            !may_have_loop_factories(db, node.module, session)
                        }
                    }))
    })
}

/// whether the test the function `definition` defines may be a coroutine or an asynchronous
/// generator function, which pytest-asyncio's `pytest_generate_tests` hook reads the `asyncio`
/// mark of: an `async def`, or a `def` with a decorator that may make it one, which is any but a
/// mark, a `staticmethod`, a `classmethod` or a `unittest.mock` patch (see [`decorators_may_mark`])
fn may_be_coroutine_test<'db>(db: &'db dyn Db, definition: Definition<'db>) -> bool {
    let DefinitionKind::Function(function) = definition.kind(db) else {
        return true;
    };
    let parsed = parsed_module(db, definition.python_file(db)).load(db);
    function.node(&parsed).is_async || decorators_may_mark(db, definition)
}

/// whether `test` collected under `node` may have an `asyncio` mark
fn may_have_asyncio_mark<'db>(
    db: &'db dyn Db,
    node: &CollectionNode<'db>,
    test: Definition<'db>,
) -> bool {
    test_applied_marks(db, node, test)
        .names()
        .is_none_or(|names| names.iter().any(|name| name == "asyncio"))
}

/// whether pytest-asyncio may fail the collection of `module`, or of a class in it, in a session
/// that may run it, so that pytest collects none of the module's tests or only some
///
/// its `pytest_generate_tests` hook does for a coroutine or asynchronous generator test that may
/// have an `asyncio` mark the hook refuses, which it reads whatever its mode, as a test without one
/// it either leaves alone or gives one with no arguments. its `pytest_pycollect_makeitem` hook
/// wrapper does for an asynchronous generator test it runs, which is any in its auto mode and one
/// with an `asyncio` mark in its strict mode, where the warning filters may make an error of the
/// warning it issues for it
fn asyncio_may_fail_collection<'db>(db: &'db dyn Db, module: ProgramFile<'db>) -> bool {
    super::project::assert_outside_home("pytest::cases::asyncio_may_fail_collection");
    *asyncio_may_fail_collection_query(db, module)
}

/// see [`asyncio_may_fail_collection`]
#[salsa::tracked]
fn asyncio_may_fail_collection_query<'db>(db: &'db dyn Db, module: ProgramFile<'db>) -> bool {
    let sessions: Vec<&SessionPlugins<'db>> = session_plugins(db, module)
        .iter()
        .filter(|session| {
            !session.is_before_pytest_9() && session.asyncio_cases() != AsyncioCases::None
        })
        .collect();
    if sessions.is_empty() {
        return false;
    }
    module_collection(db, module).nodes.iter().any(|tests| {
        tests.tests().any(|test| {
            let applied = test_applied_marks(db, tests.node(), test);
            (may_be_coroutine_test(db, test) && applied.may_refuse_asyncio)
                || may_be_async_generator_test(db, test)
                    && sessions.iter().any(|session| {
                        session.asyncio_generator_warning_raises()
                            && match session.asyncio_cases() {
                                AsyncioCases::None => false,
                                AsyncioCases::Marked => {
                                    may_have_asyncio_mark(db, tests.node(), test)
                                }
                                AsyncioCases::All => true,
                            }
                    })
        })
    })
}

/// whether the test the function `definition` defines may be an asynchronous generator function:
/// an `async def` that yields, or a `def` with a decorator that may make it one (see
/// [`may_be_coroutine_test`])
fn may_be_async_generator_test<'db>(db: &'db dyn Db, definition: Definition<'db>) -> bool {
    let DefinitionKind::Function(function) = definition.kind(db) else {
        return true;
    };
    let parsed = parsed_module(db, definition.python_file(db)).load(db);
    let node = function.node(&parsed);
    let index = semantic_index(db, definition.program_file(db));
    node.is_async
        && index
            .node_scope(NodeWithScopeRef::Function(node))
            .is_generator_function(index)
        || decorators_may_mark(db, definition)
}

/// whether a `pytest_asyncio_loop_factories` hook may serve a test collected from `module` in
/// `session`: one of a plugin the session, or any other a run may hold, registers, or of a
/// `conftest.py` serving the module's directory, as pytest-asyncio calls the hook through the
/// test's item (`item.ihook`)
fn may_have_loop_factories<'db>(
    db: &'db dyn Db,
    module: ProgramFile<'db>,
    session: &SessionPlugins<'db>,
) -> bool {
    session.has_loop_factories()
        || session_may_have_loop_factories(db, module.program(db))
        || session.conftests().iter().any(|conftest| {
            implements_hook(db, PluginScope::Module(*conftest), LOOP_FACTORIES_HOOK)
        })
}

/// whether a plugin any module or conftest a session may collect registers implements
/// `pytest_asyncio_loop_factories`, as the hooks of a plugin are called for every module collected
/// once it is registered
fn session_may_have_loop_factories<'db>(db: &'db dyn Db, program: Program<'db>) -> bool {
    super::project::assert_outside_home("pytest::cases::session_may_have_loop_factories");
    *session_may_have_loop_factories_query(db, program)
}

/// see [`session_may_have_loop_factories`]
#[salsa::tracked]
fn session_may_have_loop_factories_query<'db>(db: &'db dyn Db, program: Program<'db>) -> bool {
    collected_test_modules(db, program)
        .iter()
        .chain(collected_conftests(db, program))
        .any(|file| {
            session_plugins(db, *file)
                .iter()
                .any(SessionPlugins::has_loop_factories)
        })
}

/// whether running `file` may call `pytest.param` with marks that fail it, so that pytest collects
/// nothing from the module: `pytest.param` raises for a `usefixtures` mark. a call is taken to be
/// one wherever it passes `marks`, which `pytest.param` takes by keyword alone, other than as
/// marks spelled out by name (see [`spells_harmless_marks`]). what runs is the module's and its
/// classes' own code, with the decorators and defaults of its functions, but not their bodies
#[salsa::tracked]
fn import_may_fail_parameter_marks<'db>(db: &'db dyn Db, file: ProgramFile<'db>) -> bool {
    #[derive(Default)]
    struct Finder {
        fails: bool,
    }
    impl<'ast> Visitor<'ast> for Finder {
        fn visit_stmt(&mut self, statement: &'ast ast::Stmt) {
            if let ast::Stmt::FunctionDef(function) = statement {
                for decorator in &function.decorator_list {
                    self.visit_decorator(decorator);
                }
                for default in function
                    .parameters
                    .iter()
                    .filter_map(ast::AnyParameterRef::default)
                {
                    self.visit_expr(default);
                }
                return;
            }
            walk_stmt(self, statement);
        }

        fn visit_expr(&mut self, expression: &'ast ast::Expr) {
            match expression {
                ast::Expr::Lambda(_) => return,
                ast::Expr::Call(call)
                    if call.arguments.keywords.iter().any(|keyword| {
                        keyword.arg.as_ref().is_some_and(|arg| arg == "marks")
                            && !spells_harmless_marks(&keyword.value)
                    }) =>
                {
                    self.fails = true;
                }
                _ => {}
            }
            walk_expr(self, expression);
        }
    }
    let _home =
        super::project::HomeComputation::enter("pytest::cases::import_may_fail_parameter_marks");
    let module = parsed_module(db, file.python_file(db)).load(db);
    let mut finder = Finder::default();
    finder.visit_body(module.suite());
    finder.fails
}

/// whether `marks` spells out marks of a `mark` generator other than `usefixtures` by name, alone
/// or in a list or tuple, which `pytest.param` takes
fn spells_harmless_marks(marks: &ast::Expr) -> bool {
    match marks {
        ast::Expr::List(ast::ExprList { elts, .. })
        | ast::Expr::Tuple(ast::ExprTuple { elts, .. }) => elts.iter().all(spells_harmless_marks),
        ast::Expr::Call(call) => spells_harmless_mark(&call.func),
        mark => spells_harmless_mark(mark),
    }
}

/// whether `mark` is `<...>.mark.<name>`, or the same of a name `mark`, for a name other than
/// `usefixtures`
fn spells_harmless_mark(mark: &ast::Expr) -> bool {
    let ast::Expr::Attribute(attribute) = mark else {
        return false;
    };
    let of_mark = match attribute.value.as_ref() {
        ast::Expr::Attribute(generator) => generator.attr.as_str() == "mark",
        ast::Expr::Name(generator) => generator.id.as_str() == "mark",
        _ => false,
    };
    of_mark && attribute.attr.as_str() != "usefixtures"
}

/// what may rebind a module's names without a binding of its own, which the checker does not see
#[derive(Debug, Default, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
struct ModuleRebinds {
    /// the names a function of the module declares `global`, which its bindings there rebind
    global: Box<[Name]>,
    /// whether the module reaches a namespace, through which it may rebind any name: `globals()`,
    /// `vars()`, `locals()`, `exec`, `eval`, `sys.modules` or an object's `__dict__`
    any: bool,
}

#[salsa::tracked(returns(ref), heap_size = ruff_memory_usage::heap_size)]
fn module_rebinds<'db>(db: &'db dyn Db, file: ProgramFile<'db>) -> ModuleRebinds {
    #[derive(Default)]
    struct Finder {
        global: FxHashSet<Name>,
        any: bool,
    }
    impl<'ast> Visitor<'ast> for Finder {
        fn visit_stmt(&mut self, statement: &'ast ast::Stmt) {
            if let ast::Stmt::Global(global) = statement {
                self.global
                    .extend(global.names.iter().map(|name| name.id.clone()));
            }
            walk_stmt(self, statement);
        }

        fn visit_expr(&mut self, expression: &'ast ast::Expr) {
            match expression {
                ast::Expr::Name(name)
                    if matches!(
                        name.id.as_str(),
                        "globals" | "vars" | "locals" | "exec" | "eval"
                    ) =>
                {
                    self.any = true;
                }
                ast::Expr::Attribute(attribute)
                    if matches!(attribute.attr.as_str(), "modules" | "__dict__") =>
                {
                    self.any = true;
                }
                _ => {}
            }
            walk_expr(self, expression);
        }
    }
    let _home = super::project::HomeComputation::enter("pytest::cases::module_rebinds");
    let module = parsed_module(db, file.python_file(db)).load(db);
    let mut finder = Finder::default();
    finder.visit_body(module.suite());
    let mut global: Vec<Name> = finder.global.into_iter().collect();
    global.sort();
    ModuleRebinds {
        global: global.into_boxed_slice(),
        any: finder.any,
    }
}

/// the id a parameter set gets
#[derive(Debug, Clone, Eq, PartialEq, Hash)]
pub(super) enum SetId {
    Id(String),
    /// `pytest.HIDDEN_PARAM`, which leaves the set out of the case's id
    Hidden,
}

/// a parameter set of a parametrization, with its id
pub(super) struct ParameterSet {
    pub(super) id: SetId,
    /// the expression that writes it, where the test's binding's file does
    range: Option<TextRange>,
}

/// what the `params` of the fixtures a test asks for make of it
enum FixtureParams {
    Unparametrized,
    Parametrized(Parametrization),
}

/// one call of `Metafunc.parametrize`
struct Parametrization {
    names: Vec<Name>,
    sets: Vec<ParameterSet>,
}

/// what an id pytest 9.1 makes of a long `str` or `bytes` value is
#[derive(Clone, Copy)]
pub(super) enum LongStrings {
    /// the value, as pytest 9.1 has it
    Kept,
    /// what `parametrize_long_str_id_strategy` says, from pytest 9.2
    ByOption,
}

/// the id of a parameter set as `pytest.param(id=...)` or an element of `ids` gives it, before it
/// is checked
enum GivenId<'a, 'db> {
    /// none: the id is made from the set's values
    None,
    Hidden,
    /// `pytest.param`'s `id`, a string
    Param(String),
    /// an element of `ids`, written in the scope of the definition
    Listed(Definition<'db>, &'a ast::Expr),
}

/// what pytest makes an id of, read off a value
pub(super) enum ValueId {
    /// a `str`, which is escaped
    Text(String),
    /// a `bytes`, which is escaped
    Bytes(Vec<u8>),
    /// what goes in the id as it is
    Plain(String),
    /// none: the value is none of the types pytest names, and has no `__name__`
    Unnamed,
}

/// where the marks pytest applies to a test are held
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(super) enum MarkOrigin {
    /// a decorator of the test's function
    Function,
    /// a decorator of a class the test is collected under, or of one of its bases
    Class,
    /// a `pytestmark` of the module the test is collected from, or of a class body
    Pytestmark,
}

/// an expression that holds marks pytest applies to a test
#[derive(Debug, Clone, Copy)]
pub(super) struct MarkSite<'db> {
    /// the definition whose scope the expression is written in
    pub(super) definition: Definition<'db>,
    pub(super) expression: TextRange,
    pub(super) origin: MarkOrigin,
}

/// what a source of the marks pytest applies to a test gives (see [`Reader::each_mark`])
pub(super) enum ReadMarks<'db, T> {
    /// it is not read: it may give any marks. the function or class whose marks these are, `None`
    /// for the module's `pytestmark`
    Unknown(Option<Definition<'db>>),
    /// the expression at `site` is read as `reading` says, giving `marks` marks, and what was made
    /// of each `parametrize` mark among them
    Read {
        site: MarkSite<'db>,
        reading: MarkReading,
        marks: usize,
        parametrize: Vec<T>,
    },
}

pub(super) struct Reader<'a, 'db> {
    pub(super) db: &'db dyn Db,
    pub(super) env: ProgramEnvironment<'db>,
    /// the file of the test's binding
    pub(super) file: ProgramFile<'db>,
    /// the test's function, which the lookups of the fixtures it uses start from. `None` for a
    /// reader of marks and their values alone, which must not infer the function: the values a
    /// fixture is passed are read off the marks of tests whose types are recovered from bodies
    /// that ask for the fixture. reading what needs the function then reads nothing
    pub(super) function: Option<FunctionType<'db>>,
    pub(super) options: &'a IdOptions,
    pub(super) long_strings: LongStrings,
}

impl<'db> Reader<'_, 'db> {
    /// the parametrizations of the marks of the test `function` defines, collected under
    /// `classes`, innermost first, in the order pytest applies them, or `None` when they are not
    /// known
    fn marks(
        &self,
        function: Definition<'db>,
        classes: &[Definition<'db>],
    ) -> Option<Vec<Parametrization>> {
        let mut parametrizations = Vec::new();
        self.each_mark(
            function,
            classes,
            &mut |_, arguments| self.parametrization(arguments),
            &mut |read| match read {
                ReadMarks::Unknown(_) => None,
                ReadMarks::Read {
                    site,
                    reading,
                    marks,
                    parametrize,
                } => match reading {
                    MarkReading::Unreadable => None,
                    // what `decorators_may_mark` lets through on a function gives it no mark
                    MarkReading::NotAMark if site.origin == MarkOrigin::Function => Some(()),
                    MarkReading::NotAMark => None,
                    MarkReading::Read if marks > 1 && !parametrize.is_empty() => None,
                    MarkReading::Read => {
                        for parametrization in parametrize {
                            parametrizations.push(parametrization?);
                        }
                        Some(())
                    }
                },
            },
        )?;
        Some(parametrizations)
    }

    /// reads each mark pytest applies to the test `function` defines, collected under `classes`,
    /// innermost first, in the order it applies them (`iter_markers`): the function's decorators,
    /// the one nearest the `def` first, then each class's marks, its bases' before its own and the
    /// body's `pytestmark` before its decorators, and last the module's `pytestmark`. what each
    /// expression that holds marks gives is handed to `apply`, with what `parametrize` makes of
    /// each `parametrize` mark it may give, and a source of marks that is not read is handed to it
    /// as [`ReadMarks::Unknown`]. `apply` returning `None` stops the reading, which then gives
    /// `None`
    pub(super) fn each_mark<T>(
        &self,
        function: Definition<'db>,
        classes: &[Definition<'db>],
        parametrize: &mut dyn FnMut(MarkSite<'db>, &MarkArguments<'_, 'db>) -> T,
        apply: &mut dyn FnMut(ReadMarks<'db, T>) -> Option<()>,
    ) -> Option<()> {
        let db = self.db;
        match function.kind(db) {
            DefinitionKind::Function(function_ref) if !decorators_may_mark(db, function) => {
                let parsed = parsed_module(db, function.python_file(db)).load(db);
                for decorator in function_ref.node(&parsed).decorator_list.iter().rev() {
                    self.read_mark(
                        function,
                        &decorator.expression,
                        MarkOrigin::Function,
                        parametrize,
                        apply,
                    )?;
                }
            }
            _ => apply(ReadMarks::Unknown(Some(function)))?,
        }

        for class in classes {
            let Some(hierarchy) = self.marked_hierarchy(*class) else {
                apply(ReadMarks::Unknown(Some(*class)))?;
                continue;
            };
            for definition in hierarchy.iter().rev() {
                let DefinitionKind::Class(class_ref) = definition.kind(db) else {
                    apply(ReadMarks::Unknown(Some(*definition)))?;
                    continue;
                };
                let parsed = parsed_module(db, definition.python_file(db)).load(db);
                let node = class_ref.node(&parsed);
                let body = semantic_index(db, definition.program_file(db))
                    .node_scope(NodeWithScopeRef::Class(node))
                    .to_scope_id(db, definition.program_file(db));
                self.read_pytestmark(body, Some(*definition), parametrize, apply)?;
                for decorator in node.decorator_list.iter().rev() {
                    self.read_mark(
                        *definition,
                        &decorator.expression,
                        MarkOrigin::Class,
                        parametrize,
                        apply,
                    )?;
                }
            }
        }

        self.read_pytestmark(global_scope(db, self.file), None, parametrize, apply)
    }

    /// the classes whose marks a test collected under `class` carries, `class` itself first and
    /// its bases after it (`get_unpacked_marks(consider_mro=True)`), or `None` when they are not
    /// known
    fn marked_hierarchy(&self, class: Definition<'db>) -> Option<Vec<Definition<'db>>> {
        let db = self.db;
        let class = original_class_type(db, class)?;
        let mut hierarchy = Vec::new();
        for base in class.iter_mro(db) {
            match base {
                ClassBase::Class(base) if base.is_object(db) => {}
                ClassBase::Class(base) => {
                    hierarchy.push(base.static_class_literal(db)?.definition(db));
                }
                ClassBase::Generic => {}
                ClassBase::Protocol
                | ClassBase::TypedDict(_)
                | ClassBase::Any
                | ClassBase::Dynamic(_)
                | ClassBase::Divergent(_) => return None,
            }
        }
        Some(hierarchy)
    }

    /// reads the marks of the `pytestmark` a module or class body binds, in order (see
    /// [`ordered_pytestmark`] and [`Self::each_mark`]). `class` is the class whose body it is,
    /// `None` for a module
    fn read_pytestmark<T>(
        &self,
        scope: ScopeId<'db>,
        class: Option<Definition<'db>>,
        parametrize: &mut dyn FnMut(MarkSite<'db>, &MarkArguments<'_, 'db>) -> T,
        apply: &mut dyn FnMut(ReadMarks<'db, T>) -> Option<()>,
    ) -> Option<()> {
        let Some(marks) = ordered_pytestmark(self.db, scope) else {
            return apply(ReadMarks::Unknown(class));
        };
        for (definition, node) in marks {
            let parsed = parsed_module(self.db, definition.python_file(self.db)).load(self.db);
            let Ok(mark) = <&ast::Expr>::try_from(parsed.get_by_index(node)) else {
                apply(ReadMarks::Unknown(class))?;
                continue;
            };
            self.read_mark(definition, mark, MarkOrigin::Pytestmark, parametrize, apply)?;
        }
        Some(())
    }

    /// reads the mark `expression`, written in the scope of `definition` (see
    /// [`Self::each_mark`])
    fn read_mark<T>(
        &self,
        definition: Definition<'db>,
        expression: &ast::Expr,
        origin: MarkOrigin,
        parametrize: &mut dyn FnMut(MarkSite<'db>, &MarkArguments<'_, 'db>) -> T,
        apply: &mut dyn FnMut(ReadMarks<'db, T>) -> Option<()>,
    ) -> Option<()> {
        let site = MarkSite {
            definition,
            expression: expression.range(),
            origin,
        };
        let mut read = Vec::new();
        let mut marks = 0;
        let reading = marks::read_mark(
            self.db,
            &self.env,
            definition,
            expression,
            &mut |name, arguments| {
                marks += 1;
                if name == "parametrize" {
                    read.push(parametrize(site, arguments));
                }
            },
        );
        apply(ReadMarks::Read {
            site,
            reading,
            marks,
            parametrize: read,
        })
    }

    /// the parametrization a `parametrize` mark given `arguments` makes, or `None` when it is not
    /// known or pytest fails it
    fn parametrization(&self, arguments: &MarkArguments<'_, 'db>) -> Option<Parametrization> {
        let db = self.db;
        // `indirect`, `ids` and `scope` are keyword-only since pytest 9.1
        if arguments.is_unreadable() || arguments.positional().len() > 2 {
            return None;
        }
        for keyword in arguments.keyword_names() {
            let position = match keyword {
                "argnames" => Some(0),
                "argvalues" => Some(1),
                "indirect" | "ids" | "scope" => None,
                _ => return None,
            };
            if position.is_some_and(|position| position < arguments.positional().len()) {
                return None;
            }
        }
        let (_, argnames) = arguments.value("argnames", 0)?;
        let (names, whole_sets) = parametrize_argnames(argnames)?;
        // pytest refuses `request`, the name of its own fixture
        if names.iter().any(|name| name == "request") {
            return None;
        }
        let (values_definition, argvalues) = arguments.value("argvalues", 1)?;
        let sets = displayed_elements(argvalues)?;

        let indirect = match arguments.keyword("indirect") {
            None => Indirect::None,
            Some((definition, indirect)) => Indirect::of_value(db, indirect, &|expression| {
                self.evaluates(definition, expression, 0)
                    .then(|| decorator_expression_type(db, definition, expression))
            }),
        };
        // `_infer_parametrize_scope` takes every name to be indirect when a sequence of as many
        // names is, whichever those are, and `_resolve_args_directness` fails one not among them
        let every_name_indirect = match &indirect {
            Indirect::None => false,
            Indirect::All => true,
            Indirect::Names(indirect) => {
                if indirect.iter().any(|name| !names.contains(name)) {
                    return None;
                }
                indirect.len() == names.len()
            }
            Indirect::Unknown => return None,
        };
        match arguments.keyword("scope") {
            None => {}
            Some((_, ast::Expr::NoneLiteral(_))) => {}
            Some((_, ast::Expr::StringLiteral(scope))) if scope.value.to_str() == "function" => {}
            Some(_) => return None,
        }
        // with every name indirect, the parametrization takes the narrowest scope of the fixtures
        // it passes its values to
        if arguments.keyword("scope").is_none() && every_name_indirect {
            for name in &names {
                // a reader of marks alone reads no parametrization through the fixtures
                match lookup_fixture(db, self.function?, name) {
                    FixtureLookup::Found(fixtures) => {
                        for (fixture, _) in fixtures {
                            if !self.fixture_scope_is_function(*fixture)? {
                                return None;
                            }
                        }
                    }
                    FixtureLookup::Missing => {}
                    FixtureLookup::Request | FixtureLookup::Undetermined(_) => return None,
                }
            }
        }

        let ids = match arguments.keyword("ids") {
            None | Some((_, ast::Expr::NoneLiteral(_))) => None,
            Some((definition, ids)) => Some((definition, displayed_elements(ids)?)),
        };
        if let Some((_, ids)) = &ids
            && !ids.is_empty()
            && ids.len() != sets.len()
        {
            return None;
        }

        let mut read = Vec::with_capacity(sets.len());
        for (index, set) in sets.iter().enumerate() {
            let listed = ids
                .as_ref()
                .and_then(|(definition, ids)| Some((*definition, ids.get(index)?)));
            read.push(self.parameter_set(
                values_definition,
                set,
                &names,
                whole_sets,
                listed,
                index,
            )?);
        }
        if sets.is_empty() {
            if self.options.fails_empty_parametrization()? {
                return None;
            }
            read.push(ParameterSet {
                id: SetId::Id("NOTSET".to_owned()),
                range: None,
            });
        }
        Some(Parametrization {
            names,
            sets: self.unique(read)?,
        })
    }

    /// the parameter set `set` of a parametrization of `names`, written in the scope of
    /// `definition`, with the element of `ids` at its index
    pub(super) fn parameter_set(
        &self,
        definition: Definition<'db>,
        set: &ast::Expr,
        names: &[Name],
        whole_sets: bool,
        listed: Option<(Definition<'db>, &ast::Expr)>,
        index: usize,
    ) -> Option<ParameterSet> {
        let db = self.db;
        let given = match set {
            ast::Expr::Call(call) if self.is_pytest_param(definition, &call.func) => {
                let mut given = GivenId::None;
                for keyword in &call.arguments.keywords {
                    match keyword.arg.as_ref().map(ast::Identifier::as_str) {
                        Some("marks") if self.marks_keep_collection(definition, &keyword.value) => {
                        }
                        Some("id") => given = self.param_id(definition, &keyword.value)?,
                        _ => return None,
                    }
                }
                given
            }
            _ => GivenId::None,
        };
        let values = self.set_values(definition, set, names.len(), whole_sets)?;
        let given = match (given, listed) {
            (GivenId::None, Some((_, ast::Expr::NoneLiteral(_))) | None) => GivenId::None,
            (GivenId::None, Some((ids_definition, listed))) => {
                if self.is_hidden_param(ids_definition, listed) {
                    GivenId::Hidden
                } else {
                    GivenId::Listed(ids_definition, listed)
                }
            }
            (given, _) => given,
        };
        let id = match given {
            GivenId::Hidden => SetId::Hidden,
            GivenId::Param(id) => SetId::Id(self.escaped_text(&id)?),
            GivenId::Listed(definition, listed) => {
                SetId::Id(match self.value_id(definition, listed)? {
                    ValueId::Text(text) => self.escaped_text(&text)?,
                    ValueId::Bytes(bytes) => self.escaped_bytes(&bytes)?,
                    ValueId::Plain(plain) => plain,
                    // pytest fails an element of `ids` it makes no id of
                    ValueId::Unnamed => return None,
                })
            }
            GivenId::None => {
                let mut parts = Vec::with_capacity(values.len());
                for (value, name) in values.iter().zip(names) {
                    parts.push(self.generated_id(definition, value, name, index)?);
                }
                SetId::Id(parts.join("-"))
            }
        };
        Some(ParameterSet {
            id,
            range: (definition.program_file(db) == self.file).then(|| set.range()),
        })
    }

    /// the values pytest passes `names` names from the parameter set `set`, written in the scope
    /// of `definition`, in order, each set being the value of the one name where `whole_sets`
    /// says. `None` when they are not read: the set is not written out, or holds a number of values
    /// other than the number of names, which pytest fails (`ParameterSet.extract_from`)
    ///
    /// a whole set that is not a call of `pytest.param` is the value as it is written, which the
    /// caller has to tell apart from a `ParameterSet` (see [`Self::may_be_parameter_set`])
    pub(super) fn set_values<'e>(
        &self,
        definition: Definition<'db>,
        set: &'e ast::Expr,
        names: usize,
        whole_sets: bool,
    ) -> Option<Vec<&'e ast::Expr>> {
        let values: Vec<&ast::Expr> = match set {
            ast::Expr::Call(call) if self.is_pytest_param(definition, &call.func) => {
                if call.arguments.args.iter().any(ast::Expr::is_starred_expr) {
                    return None;
                }
                call.arguments.args.iter().collect()
            }
            set if whole_sets => vec![set],
            set => displayed_elements(set)?.iter().collect(),
        };
        (values.len() == names).then_some(values)
    }

    /// whether `value`, written in the scope of `definition` and typed `ty`, may be a
    /// `ParameterSet`, which pytest takes as a parameter set of its own rather than as the value of
    /// a parametrization of one name: anything but what a literal, a display, a comprehension or a
    /// lambda makes, a call of a class that makes an instance of itself that is not a
    /// `ParameterSet`, or a value of a type disjoint from it
    pub(super) fn may_be_parameter_set(
        &self,
        definition: Definition<'db>,
        value: &ast::Expr,
        ty: Type<'db>,
    ) -> bool {
        let db = self.db;
        match value {
            ast::Expr::StringLiteral(_)
            | ast::Expr::BytesLiteral(_)
            | ast::Expr::FString(_)
            | ast::Expr::TString(_)
            | ast::Expr::NumberLiteral(_)
            | ast::Expr::BooleanLiteral(_)
            | ast::Expr::NoneLiteral(_)
            | ast::Expr::EllipsisLiteral(_)
            | ast::Expr::List(_)
            | ast::Expr::Tuple(_)
            | ast::Expr::Set(_)
            | ast::Expr::Dict(_)
            | ast::Expr::ListComp(_)
            | ast::Expr::SetComp(_)
            | ast::Expr::DictComp(_)
            | ast::Expr::Generator(_)
            | ast::Expr::Lambda(_) => return false,
            _ => {}
        }
        let Some(parameter_set) = known_module_symbol(
            db,
            &self.env,
            KnownModule::PytestMarkStructures,
            "ParameterSet",
        )
        .place
        .ignore_possibly_undefined() else {
            return true;
        };
        if let ast::Expr::Call(call) = value
            && self.holds_class(definition, &call.func, 0)
            && let Type::ClassLiteral(class) = decorator_expression_type(db, definition, &call.func)
            && makes_exact_instance(db, class)
            && let Type::ClassLiteral(parameter_set) = parameter_set
        {
            return class.iter_mro(db).any(|base| {
                matches!(base, ClassBase::Class(base) if base.class_literal(db) == parameter_set)
            });
        }
        self.type_may_be_parameter_set(ty)
    }

    /// whether a value of type `ty` may be a `ParameterSet`: its type is not disjoint from it
    pub(super) fn type_may_be_parameter_set(&self, ty: Type<'db>) -> bool {
        let db = self.db;
        let Some(parameter_set) = known_module_symbol(
            db,
            &self.env,
            KnownModule::PytestMarkStructures,
            "ParameterSet",
        )
        .place
        .ignore_possibly_undefined() else {
            return true;
        };
        parameter_set
            .to_instance_approximation(db, &self.env)
            .is_none_or(|instance| !ty.is_disjoint_from(db, &self.env, instance))
    }

    /// the id `pytest.param(..., id=id)` gives its set, written in the scope of `definition`
    fn param_id(
        &self,
        definition: Definition<'db>,
        id: &ast::Expr,
    ) -> Option<GivenId<'static, 'db>> {
        if self.is_hidden_param(definition, id) {
            return Some(GivenId::Hidden);
        }
        if !self.evaluates(definition, id, 0) {
            return None;
        }
        let ty = decorator_expression_type(self.db, definition, id);
        if ty.is_none(self.db) {
            return Some(GivenId::None);
        }
        Some(GivenId::Param(
            ty.as_string_literal()?.value(self.db).to_owned(),
        ))
    }

    /// the part of a generated id the value `value` of the argument `name` makes, in the set at
    /// `index` (`IdMaker._idval`)
    fn generated_id(
        &self,
        definition: Definition<'db>,
        value: &ast::Expr,
        name: &Name,
        index: usize,
    ) -> Option<String> {
        let by_name = || format!("{name}{index}");
        let long = |length: usize, digest: &[u8]| -> Option<Option<String>> {
            if length <= 100 {
                return Some(None);
            }
            match self.long_strings {
                LongStrings::Kept => Some(None),
                LongStrings::ByOption => match self.options.long_string_ids()? {
                    LongStringIds::Legacy => Some(None),
                    LongStringIds::Short => Some(Some(by_name())),
                    LongStringIds::Sha256 => Some(Some(hex(&Sha256::digest(digest)))),
                    LongStringIds::Disallow => None,
                },
            }
        };
        Some(match self.value_id(definition, value)? {
            ValueId::Text(text) => match long(text.chars().count(), text.as_bytes())? {
                Some(id) => id,
                None => self.escaped_text(&text)?,
            },
            ValueId::Bytes(bytes) => match long(bytes.len(), &bytes)? {
                Some(id) => id,
                None => self.escaped_bytes(&bytes)?,
            },
            ValueId::Plain(plain) => plain,
            ValueId::Unnamed => by_name(),
        })
    }

    /// what pytest makes an id of in `value`, written in the scope of `definition`
    /// (`IdMaker._idval_from_value`), or `None` when that is not known
    pub(super) fn value_id(
        &self,
        definition: Definition<'db>,
        value: &ast::Expr,
    ) -> Option<ValueId> {
        let db = self.db;
        if !self.evaluates(definition, value, 0) {
            return None;
        }
        let ty = decorator_expression_type(db, definition, value);
        if ty.is_none(db) {
            return Some(ValueId::Plain("None".to_owned()));
        }
        if let Some(literal) = ty.as_literal_value_kind() {
            return match literal {
                LiteralValueTypeKind::String(string) => {
                    Some(ValueId::Text(string.value(db).to_owned()))
                }
                LiteralValueTypeKind::Bytes(bytes) => {
                    Some(ValueId::Bytes(bytes.value(db).to_vec()))
                }
                LiteralValueTypeKind::Int(int) => Some(ValueId::Plain(int.as_i64().to_string())),
                LiteralValueTypeKind::Bool(value) => Some(ValueId::Plain(
                    if value { "True" } else { "False" }.to_owned(),
                )),
                LiteralValueTypeKind::Float(float) => {
                    float_repr(float.as_f64(), true).map(ValueId::Plain)
                }
                LiteralValueTypeKind::Complex(complex) => {
                    complex_repr(complex.re(db), complex.im(db)).map(ValueId::Plain)
                }
                LiteralValueTypeKind::Enum(member) => {
                    let class = member.enum_class(db);
                    is_plain_enum(db, class)
                        .then(|| ValueId::Plain(format!("{}.{}", class.name(db), member.name(db))))
                }
                LiteralValueTypeKind::LiteralString
                | LiteralValueTypeKind::Template(_)
                | LiteralValueTypeKind::IntRange(_) => None,
            };
        }
        match ty {
            Type::ClassLiteral(class) => {
                return keeps_name(db, class).then(|| ValueId::Plain(class.name(db).to_string()));
            }
            Type::FunctionLiteral(function) => {
                // a function the module binds once, whose `__name__` nothing changes
                let ast::Expr::Name(name) = value else {
                    return None;
                };
                let definition = function.definition(db);
                let named = function_name_attribute(db, definition.program_file(db), &name.id)?;
                return (definition.program_file(db) == self.file
                    && definition.scope(db) == global_scope(db, self.file)
                    && *function.name(db) == named)
                    .then(|| ValueId::Plain(named.to_string()));
            }
            _ => {}
        }
        match value {
            ast::Expr::Lambda(_) => Some(ValueId::Plain("<lambda>".to_owned())),
            ast::Expr::Generator(_) => Some(ValueId::Plain("<genexpr>".to_owned())),
            ast::Expr::NumberLiteral(_) | ast::Expr::UnaryOp(_) => float_literal(value)
                .and_then(|float| float_repr(float, true))
                .map(ValueId::Plain),
            ast::Expr::List(_)
            | ast::Expr::Tuple(_)
            | ast::Expr::Set(_)
            | ast::Expr::Dict(_)
            | ast::Expr::ListComp(_)
            | ast::Expr::SetComp(_)
            | ast::Expr::DictComp(_)
            | ast::Expr::EllipsisLiteral(_) => Some(ValueId::Unnamed),
            ast::Expr::Call(call) => {
                let Type::ClassLiteral(class) =
                    decorator_expression_type(db, definition, &call.func)
                else {
                    return None;
                };
                (makes_exact_instance(db, class)
                    && ty.member(db, &self.env, "__name__").place.is_undefined())
                .then_some(ValueId::Unnamed)
            }
            _ => None,
        }
    }

    /// whether the value of `expression`, written in the scope of `definition`, is one the checker
    /// computes from the expression itself, which its type then gives: a literal, an operation on
    /// such values, a display, comprehension, lambda or generator, whose ids do not depend on what
    /// they hold, a name certainly bound to such a value (see [`Self::name_binding`]), a member of
    /// an enum such a name holds, or a call of a class it holds
    ///
    /// the type of any other expression may not be what it holds when pytest runs: it may be what
    /// a declaration, a `cast` or a call's return type says, or what narrowing leaves, it may
    /// depend on `TYPE_CHECKING` or on the configured python version or platform, none of which
    /// need hold then, and a name another module binds, a builtin among them, may have been
    /// rebound by a `conftest.py`
    pub(super) fn evaluates(
        &self,
        definition: Definition<'db>,
        expression: &ast::Expr,
        depth: usize,
    ) -> bool {
        if depth > 16 {
            return false;
        }
        match expression {
            // the parser reads a lone surrogate as U+FFFD, which is then not what the literal holds
            ast::Expr::StringLiteral(literal) => {
                !literal.value.to_str().contains(char::REPLACEMENT_CHARACTER)
            }
            ast::Expr::BytesLiteral(_)
            | ast::Expr::NumberLiteral(_)
            | ast::Expr::BooleanLiteral(_)
            | ast::Expr::NoneLiteral(_)
            | ast::Expr::EllipsisLiteral(_)
            | ast::Expr::List(_)
            | ast::Expr::Tuple(_)
            | ast::Expr::Set(_)
            | ast::Expr::Dict(_)
            | ast::Expr::ListComp(_)
            | ast::Expr::SetComp(_)
            | ast::Expr::DictComp(_)
            | ast::Expr::Lambda(_)
            | ast::Expr::Generator(_) => true,
            ast::Expr::UnaryOp(unary) => self.evaluates(definition, &unary.operand, depth + 1),
            ast::Expr::BinOp(binary) => {
                self.evaluates(definition, &binary.left, depth + 1)
                    && self.evaluates(definition, &binary.right, depth + 1)
            }
            ast::Expr::Name(name) => self.name_binding(definition, name, depth).is_some(),
            // a member of an enum, which nothing can rebind
            ast::Expr::Attribute(attribute) => {
                self.holds_class(definition, &attribute.value, depth)
                    && matches!(
                        decorator_expression_type(self.db, definition, expression)
                            .as_literal_value_kind(),
                        Some(LiteralValueTypeKind::Enum(_))
                    )
            }
            ast::Expr::Call(call) => self.holds_class(definition, &call.func, depth),
            _ => false,
        }
    }

    /// whether `expression`, written in the scope of `definition`, is a name certainly bound by a
    /// `class` statement (see [`Self::name_binding`])
    fn holds_class(
        &self,
        definition: Definition<'db>,
        expression: &ast::Expr,
        depth: usize,
    ) -> bool {
        let ast::Expr::Name(name) = expression else {
            return false;
        };
        self.name_binding(definition, name, depth)
            .is_some_and(|binding| matches!(binding.kind(self.db), DefinitionKind::Class(_)))
    }

    /// the binding `name`, read in the scope of `definition`, certainly holds where it is read:
    /// the one binding that may reach it at runtime, made before it by a statement of the module or
    /// class body it is read in, outside any compound statement, that is an assignment of a value
    /// the checker computes (see [`Self::evaluates`]) to the name alone, or a `class` or `def`
    /// statement with no decorator. `None` for any other, and for a name the module may rebind
    /// without a binding (see [`module_rebinds`])
    fn name_binding(
        &self,
        definition: Definition<'db>,
        name: &ast::ExprName,
        depth: usize,
    ) -> Option<Definition<'db>> {
        let db = self.db;
        let file = definition.program_file(db);
        let rebinds = module_rebinds(db, file);
        if rebinds.any || rebinds.global.contains(&name.id) {
            return None;
        }
        let reaching = marks::reaching_definitions(db, file, name)?;
        let [binding] = reaching.as_slice() else {
            return None;
        };
        let module = parsed_module(db, binding.python_file(db)).load(db);
        let body: &[ast::Stmt] = match binding.scope(db).node(db) {
            NodeWithScopeKind::Module => module.suite(),
            NodeWithScopeKind::Class(class) => &class.node(&module).body,
            _ => return None,
        };
        let range = binding.full_range(db, &module).range();
        let statement = body
            .iter()
            .find(|statement| statement.range().contains_range(range))?;
        if statement.end() > name.start() {
            return None;
        }
        let certain = match (binding.kind(db), statement) {
            (DefinitionKind::Assignment(assignment), ast::Stmt::Assign(statement)) => {
                assignment.unpack().is_none()
                    && assignment.target(&module).is_name_expr()
                    && assignment.value(&module).range() == statement.value.range()
                    && self.evaluates(*binding, &statement.value, depth + 1)
            }
            (DefinitionKind::Class(class), ast::Stmt::ClassDef(statement)) => {
                class.node(&module).range() == statement.range()
                    && statement.decorator_list.is_empty()
            }
            (DefinitionKind::Function(function), ast::Stmt::FunctionDef(statement)) => {
                function.node(&module).range() == statement.range()
                    && statement.decorator_list.is_empty()
            }
            _ => false,
        };
        certain.then_some(*binding)
    }

    /// whether the `marks` of a `pytest.param`, written in the scope of `definition`, leave the
    /// test collected: each is read, and none is `usefixtures`, which `pytest.param` fails
    fn marks_keep_collection(&self, definition: Definition<'db>, marks: &ast::Expr) -> bool {
        let marks = match displayed_elements(marks) {
            Some(elements) => elements,
            None => std::slice::from_ref(marks),
        };
        marks.iter().all(|mark| {
            let mut harmless = true;
            let reading = marks::read_mark(self.db, &self.env, definition, mark, &mut |name, _| {
                harmless &= name != "usefixtures";
            });
            reading == MarkReading::Read && harmless
        })
    }

    /// whether `callee`, written in the scope of `definition`, is `pytest.param`
    pub(super) fn is_pytest_param(&self, definition: Definition<'db>, callee: &ast::Expr) -> bool {
        is_known_module_symbol(
            self.db,
            &self.env,
            decorator_expression_type(self.db, definition, callee),
            KnownModule::Pytest,
            "param",
        )
    }

    /// whether `expression`, written in the scope of `definition`, is `pytest.HIDDEN_PARAM`
    pub(super) fn is_hidden_param(
        &self,
        definition: Definition<'db>,
        expression: &ast::Expr,
    ) -> bool {
        is_hidden_param(self.db, &self.env, definition, expression)
    }

    /// `text`, escaped as the configuration has pytest escape it (`_ascii_escaped_by_config`)
    fn escaped_text(&self, text: &str) -> Option<String> {
        Some(if self.options.escapes()? {
            ascii_escaped(text)
        } else {
            text.to_owned()
        })
    }

    /// `bytes`, escaped as the configuration has pytest escape it, or `None` where it puts them in
    /// the id unescaped, which it cannot join with the other parts
    fn escaped_bytes(&self, bytes: &[u8]) -> Option<String> {
        self.options.escapes()?.then(|| ascii_escaped_bytes(bytes))
    }

    /// `ids`, told apart as `IdMaker.make_unique_parameterset_ids` does: an id given twice gets
    /// its number of times seen so far, after an `_` when it ends in a digit, skipping numbers that
    /// make an id given already. `None` when pytest fails them instead
    fn unique(&self, sets: Vec<ParameterSet>) -> Option<Vec<ParameterSet>> {
        let mut ids: Vec<SetId> = sets.iter().map(|set| set.id.clone()).collect();
        let mut counts: FxHashMap<SetId, usize> = FxHashMap::default();
        for id in &ids {
            *counts.entry(id.clone()).or_default() += 1;
        }
        if counts.len() != ids.len() {
            if self.options.refuses_duplicate_ids()? {
                return None;
            }
            let mut suffixes: FxHashMap<String, usize> = FxHashMap::default();
            for index in 0..ids.len() {
                if counts.get(&ids[index]).is_none_or(|count| *count <= 1) {
                    continue;
                }
                let SetId::Id(id) = ids[index].clone() else {
                    // pytest fails a parametrization hiding the ids of several sets
                    return None;
                };
                let separator = match id.chars().last() {
                    Some(last) if last.is_ascii_digit() => "_",
                    Some(last) if !last.is_ascii() && last.is_numeric() => return None,
                    _ => "",
                };
                let suffix = suffixes.entry(id.clone()).or_default();
                let mut new = format!("{id}{separator}{suffix}");
                while ids.contains(&SetId::Id(new.clone())) {
                    *suffix += 1;
                    new = format!("{id}{separator}{suffix}");
                }
                ids[index] = SetId::Id(new);
                *suffix += 1;
            }
        }
        Some(
            sets.into_iter()
                .zip(ids)
                .map(|(set, id)| ParameterSet { id, ..set })
                .collect(),
        )
    }

    /// the parametrization `pytest_generate_tests` of pytest's fixture manager makes for the
    /// fixtures with `params` among `closure`, those of the names `marked` are passed by marks left
    /// out, or `None` when that is not known: more than one fixture has `params`, whose order pytest
    /// takes from how it finds them, or one's are not read
    fn fixture_parametrization(
        &self,
        closure: &[Name],
        marked: &FxHashSet<&Name>,
    ) -> Option<FixtureParams> {
        let mut found = FixtureParams::Unparametrized;
        for name in closure {
            if marked.contains(name) {
                continue;
            }
            let FixtureParams::Parametrized(parametrization) =
                // a reader of marks alone reads no fixture's `params`
                self.fixture_params(self.function?, name, 0)?
            else {
                continue;
            };
            if matches!(found, FixtureParams::Parametrized(_)) {
                return None;
            }
            found = FixtureParams::Parametrized(parametrization);
        }
        Some(found)
    }

    /// the parametrization the fixture `requester` finds by `name` makes, or the one it overrides
    /// that it asks for, when it has none of its own
    fn fixture_params(
        &self,
        requester: FunctionType<'db>,
        name: &Name,
        depth: usize,
    ) -> Option<FixtureParams> {
        let db = self.db;
        if depth > 16 {
            return None;
        }
        let fixtures = match lookup_fixture(db, requester, name) {
            FixtureLookup::Found(fixtures) => fixtures,
            FixtureLookup::Request | FixtureLookup::Missing => {
                return Some(FixtureParams::Unparametrized);
            }
            FixtureLookup::Undetermined(_) => return None,
        };
        let mut found = FixtureParams::Unparametrized;
        for (fixture, _) in fixtures {
            let params = match self.declared_params(*fixture, name)? {
                FixtureParams::Unparametrized => {
                    let DefinitionKind::Function(_) = fixture.kind(db) else {
                        continue;
                    };
                    let function = infer_definition_types(db, *fixture).function_type(*fixture)?;
                    if fixture_argument_names(db, function)?.contains(name) {
                        self.fixture_params(function, name, depth + 1)?
                    } else {
                        FixtureParams::Unparametrized
                    }
                }
                params @ FixtureParams::Parametrized(_) => params,
            };
            if let FixtureParams::Parametrized(params) = params {
                // fixtures found under different nodes, one of them parametrized
                if fixtures.len() > 1 {
                    return None;
                }
                found = FixtureParams::Parametrized(params);
            }
        }
        Some(found)
    }

    /// the parametrization the `params` of the fixture `definition` declares as `name` make, or
    /// `None` when they are not read
    fn declared_params(&self, definition: Definition<'db>, name: &Name) -> Option<FixtureParams> {
        let db = self.db;
        let parsed = parsed_module(db, definition.python_file(db)).load(db);
        let arguments = match definition.kind(db) {
            DefinitionKind::Function(_) => match fixture_decorator(db, definition, &parsed)? {
                FixtureDecorator::Bare => None,
                FixtureDecorator::Called(arguments) => Some(arguments),
            },
            // `fixture(params=...)(function)`, as pytest-mock declares its fixtures, is not read
            _ => {
                let value = assigned_value(db, definition, &parsed)?;
                let call = value.as_call_expr()?;
                let keywords = match call.func.as_ref() {
                    ast::Expr::Call(marker) => &marker.arguments.keywords,
                    _ => &call.arguments.keywords,
                };
                if keywords
                    .iter()
                    .any(|keyword| keyword.arg.as_ref().is_none_or(|arg| arg == "params"))
                {
                    return None;
                }
                return Some(FixtureParams::Unparametrized);
            }
        };
        let Some(arguments) = arguments else {
            return Some(FixtureParams::Unparametrized);
        };
        if arguments
            .keywords
            .iter()
            .any(|keyword| keyword.arg.is_none())
        {
            return None;
        }
        let params = match arguments.find_keyword("params") {
            None => return Some(FixtureParams::Unparametrized),
            Some(keyword) if keyword.value.is_none_literal_expr() => {
                return Some(FixtureParams::Unparametrized);
            }
            Some(keyword) => displayed_elements(&keyword.value)?,
        };
        if !self.fixture_scope_is_function(definition)? {
            return None;
        }
        let ids = match arguments.find_keyword("ids") {
            None => None,
            Some(keyword) if keyword.value.is_none_literal_expr() => None,
            Some(keyword) => Some(displayed_elements(&keyword.value)?),
        };
        if let Some(ids) = ids
            && !ids.is_empty()
            && ids.len() != params.len()
        {
            return None;
        }
        let names = [name.clone()];
        let mut sets = Vec::with_capacity(params.len());
        for (index, param) in params.iter().enumerate() {
            let listed = ids.and_then(|ids| Some((definition, ids.get(index)?)));
            let mut set = self.parameter_set(definition, param, &names, true, listed, index)?;
            // a fixture's parameter set is not the test's to point at
            set.range = None;
            sets.push(set);
        }
        if sets.is_empty() {
            if self.options.fails_empty_parametrization()? {
                return None;
            }
            sets.push(ParameterSet {
                id: SetId::Id("NOTSET".to_owned()),
                range: None,
            });
        }
        Some(FixtureParams::Parametrized(Parametrization {
            names: names.to_vec(),
            sets: self.unique(sets)?,
        }))
    }

    /// whether the fixture `definition` declares is function-scoped, `None` when its scope is not
    /// read
    fn fixture_scope_is_function(&self, definition: Definition<'db>) -> Option<bool> {
        let db = self.db;
        let parsed = parsed_module(db, definition.python_file(db)).load(db);
        let DefinitionKind::Function(function) = definition.kind(db) else {
            return None;
        };
        let decorators = function_known_decorators(db, definition);
        for decorator in &function.node(&parsed).decorator_list {
            let (callee, arguments) = match &decorator.expression {
                ast::Expr::Call(call) => (call.func.as_ref(), Some(&call.arguments)),
                expression => (expression, None),
            };
            let Some(Type::FunctionLiteral(decorator)) = decorators.expression_type(callee) else {
                continue;
            };
            if !decorator
                .known(db)
                .is_some_and(KnownFunction::declares_pytest_fixture)
            {
                continue;
            }
            let Some(arguments) = arguments else {
                return Some(true);
            };
            if arguments
                .keywords
                .iter()
                .any(|keyword| keyword.arg.is_none())
            {
                return None;
            }
            return match arguments
                .find_keyword("scope")
                .map(|keyword| &keyword.value)
            {
                None => Some(true),
                Some(ast::Expr::StringLiteral(scope)) => Some(scope.value.to_str() == "function"),
                Some(_) => None,
            };
        }
        None
    }
}

/// how pytest's fixture decorator is applied to a `def`
pub(super) enum FixtureDecorator<'a> {
    /// written without a call
    Bare,
    /// called with these arguments
    Called(&'a ast::Arguments),
}

/// how pytest's fixture decorator declares the fixture the `def` `definition` defines, read from
/// `parsed`, its module, or `None` where no decorator of it is the fixture decorator
pub(super) fn fixture_decorator<'a, 'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    parsed: &'a ParsedModuleRef,
) -> Option<FixtureDecorator<'a>> {
    let DefinitionKind::Function(function) = definition.kind(db) else {
        return None;
    };
    let decorators = function_known_decorators(db, definition);
    function
        .node(parsed)
        .decorator_list
        .iter()
        .find_map(|decorator| {
            let (callee, applied) = match &decorator.expression {
                ast::Expr::Call(call) => (
                    call.func.as_ref(),
                    FixtureDecorator::Called(&call.arguments),
                ),
                expression => (expression, FixtureDecorator::Bare),
            };
            match decorators.expression_type(callee) {
                Some(Type::FunctionLiteral(decorator))
                    if decorator
                        .known(db)
                        .is_some_and(KnownFunction::declares_pytest_fixture) =>
                {
                    Some(applied)
                }
                _ => None,
            }
        })
}

/// whether `expression`, written in the scope of `definition`, is `pytest.HIDDEN_PARAM`
pub(super) fn is_hidden_param<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    definition: Definition<'db>,
    expression: &ast::Expr,
) -> bool {
    let crate::place::Place::Defined(place) =
        known_module_symbol(db, env, KnownModule::Pytest, "HIDDEN_PARAM").place
    else {
        return false;
    };
    place.ty.is_singleton(db, env)
        && decorator_expression_type(db, definition, expression) == place.ty
}

/// the marks the `pytestmark` a module or class body binds holds, in order, each with the
/// definition whose value holds it, or `None` when they are not known: it is bound more than once,
/// may be unbound, holds anything but marks in a list or tuple display, maybe joined with `+` or
/// held by a name bound once, here or in a module it is imported from, or may be changed after it
/// is made
pub(super) fn ordered_pytestmark<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
) -> Option<Vec<(Definition<'db>, NodeIndex)>> {
    let table = place_table(db, scope);
    let Some(symbol) = table
        .symbol_id("pytestmark")
        .filter(|symbol| table.symbol(*symbol).is_bound())
    else {
        return Some(Vec::new());
    };
    let mut definitions = Vec::new();
    for binding in use_def_map(db, scope).end_of_scope_symbol_bindings(symbol) {
        match binding.binding {
            DefinitionState::Defined(definition) => {
                if marks::definition_may_run(db, definition) && !definitions.contains(&definition) {
                    definitions.push(definition);
                }
            }
            DefinitionState::Undefined | DefinitionState::Deleted => return None,
        }
    }
    let file = scope.program_file(db);
    if scope == global_scope(db, file)
        && marks::module_definitions(db, file, "pytestmark")? != definitions
    {
        return None;
    }
    let [definition] = definitions.as_slice() else {
        return None;
    };
    let mut elements = Vec::new();
    let mut holders = vec![(file, Name::new_static("pytestmark"))];
    held_marks(db, *definition, &mut elements, &mut holders, 0)?;
    if lists_may_be_mutated(db, holders) {
        return None;
    }
    Some(elements)
}

/// the marks the value `definition` assigns holds, in order (see [`ordered_pytestmark`])
fn held_marks<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    elements: &mut Vec<(Definition<'db>, NodeIndex)>,
    holders: &mut Vec<(ProgramFile<'db>, Name)>,
    depth: usize,
) -> Option<()> {
    if depth > 16 {
        return None;
    }
    let parsed = parsed_module(db, definition.python_file(db)).load(db);
    let value = assigned_value(db, definition, &parsed)?;
    held_in(db, definition, value, elements, holders, depth)
}

fn held_in<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    value: &ast::Expr,
    elements: &mut Vec<(Definition<'db>, NodeIndex)>,
    holders: &mut Vec<(ProgramFile<'db>, Name)>,
    depth: usize,
) -> Option<()> {
    match value {
        // `get_unpacked_marks` takes anything but a list for one mark, and fails a tuple, so that
        // pytest collects nothing the `pytestmark` marks
        ast::Expr::Tuple(_) => None,
        ast::Expr::List(ast::ExprList { elts, .. }) => {
            for mark in elts {
                if mark.is_starred_expr() {
                    return None;
                }
                elements.push((definition, mark.node_index().load()));
            }
            Some(())
        }
        ast::Expr::BinOp(ast::ExprBinOp {
            left,
            op: ast::Operator::Add,
            right,
            ..
        }) => {
            held_in(db, definition, left, elements, holders, depth)?;
            held_in(db, definition, right, elements, holders, depth)
        }
        // a name holding a list of marks, which a single mark held by a name is not
        ast::Expr::Name(name)
            if !may_be_mark_decorator(
                db,
                &ProgramEnvironment::from_file(definition.program_file(db)),
                decorator_expression_type(db, definition, value),
            ) =>
        {
            let reaching = marks::reaching_definitions(db, definition.program_file(db), name)?;
            let [reaching] = reaching.as_slice() else {
                return None;
            };
            let held = marks::value_definitions(db, *reaching)?;
            let [held] = held.as_slice() else {
                return None;
            };
            holders.push((definition.program_file(db), name.id.clone()));
            // a list imported from another module may be changed there, by its name there
            if held != reaching {
                holders.push((held.program_file(db), Name::new(held.name(db)?)));
            }
            held_marks(db, *held, elements, holders, depth + 1)
        }
        mark => {
            elements.push((definition, mark.node_index().load()));
            Some(())
        }
    }
}

/// the names `argnames` gives, and whether each parameter set is passed whole, as the value of the
/// one name (`ParameterSet._parse_parametrize_args`): a string of names separated by commas, each
/// stripped, or a list or tuple of strings, taken as they are
pub(super) fn parametrize_argnames(argnames: &ast::Expr) -> Option<(Vec<Name>, bool)> {
    match argnames {
        ast::Expr::StringLiteral(literal) => {
            let text = literal.value.to_str();
            let names: Vec<Name> = text
                .split(',')
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(Name::new)
                .collect();
            let trailing_comma = text.trim_end().ends_with(',');
            let whole = names.len() == 1 && !trailing_comma;
            Some((names, whole))
        }
        ast::Expr::List(ast::ExprList { elts, .. })
        | ast::Expr::Tuple(ast::ExprTuple { elts, .. }) => Some((
            elts.iter()
                .map(|element| {
                    element
                        .as_string_literal_expr()
                        .map(|literal| Name::new(literal.value.to_str()))
                })
                .collect::<Option<_>>()?,
            false,
        )),
        _ => None,
    }
}

/// the elements of a list or tuple display holding no starred element
pub(super) fn displayed_elements(expression: &ast::Expr) -> Option<&[ast::Expr]> {
    let elements = match expression {
        ast::Expr::List(list) => &list.elts[..],
        ast::Expr::Tuple(tuple) => &tuple.elts[..],
        _ => return None,
    };
    (!elements.iter().any(ast::Expr::is_starred_expr)).then_some(elements)
}

/// the value of a float literal, maybe negated, as a `.py` module's checker leaves it `float`
fn float_literal(expression: &ast::Expr) -> Option<f64> {
    match expression {
        ast::Expr::NumberLiteral(ast::ExprNumberLiteral {
            value: ast::Number::Float(value),
            ..
        }) => Some(*value),
        ast::Expr::UnaryOp(ast::ExprUnaryOp {
            op: ast::UnaryOp::USub,
            operand,
            ..
        }) => float_literal(operand).map(|value| -value),
        ast::Expr::UnaryOp(ast::ExprUnaryOp {
            op: ast::UnaryOp::UAdd,
            operand,
            ..
        }) => float_literal(operand),
        _ => None,
    }
}

/// whether `str` of a member of the enum `class` is `Class.MEMBER`: `Enum.__str__` is the one it
/// reaches, and no data type it mixes in, which pytest names first, comes before `enum.Enum`
fn is_plain_enum<'db>(db: &'db dyn Db, class: ClassLiteral<'db>) -> bool {
    for base in class.iter_mro(db) {
        let ClassBase::Class(base) = base else {
            return false;
        };
        let Some((base, _)) = base.static_class_literal_and_specialization(db) else {
            return false;
        };
        if base.is_known(db, KnownClass::Enum) {
            return true;
        }
        let module =
            ty_module_resolver::file_to_module(db, base.program_file(db).resolver_file(db));
        // `IntEnum`, `StrEnum`, `Flag` and the others the standard library derives
        if module.is_some_and(|module| module.name(db).as_str() == "enum")
            || place_table(db, base.body_scope(db))
                .symbol_by_name("__str__")
                .is_some_and(Symbol::is_bound)
        {
            return false;
        }
    }
    false
}

/// whether the `__name__` of the class `class` is its name, as `type` gives it: no metaclass but
/// `type` binds `__name__`
fn keeps_name<'db>(db: &'db dyn Db, class: ClassLiteral<'db>) -> bool {
    let Type::ClassLiteral(metaclass) = class.metaclass(db) else {
        return false;
    };
    metaclass.iter_mro(db).all(|base| match base {
        ClassBase::Class(base) => base
            .static_class_literal_and_specialization(db)
            .is_some_and(|(base, _)| {
                base.is_known(db, KnownClass::Type)
                    || base.is_known(db, KnownClass::Object)
                    || !place_table(db, base.body_scope(db))
                        .symbol_by_name("__name__")
                        .is_some_and(Symbol::is_bound)
            }),
        _ => false,
    })
}

/// whether calling the class `class` makes an instance of it and of nothing else: its metaclass is
/// `type`, and nothing in its hierarchy but `object` binds `__new__`, nor reads attributes its own
/// way through `__getattr__` or `__getattribute__`
fn makes_exact_instance<'db>(db: &'db dyn Db, class: ClassLiteral<'db>) -> bool {
    let is_type = matches!(class.metaclass(db), Type::ClassLiteral(metaclass)
        if metaclass.is_known(db, KnownClass::Type));
    is_type
        && class.iter_mro(db).all(|base| match base {
            ClassBase::Class(base) if base.is_object(db) => true,
            ClassBase::Class(base) => base
                .static_class_literal_and_specialization(db)
                .is_some_and(|(base, _)| {
                    let table = place_table(db, base.body_scope(db));
                    ["__new__", "__getattr__", "__getattribute__", "__name__"]
                        .iter()
                        .all(|name| !table.symbol_by_name(name).is_some_and(Symbol::is_bound))
                }),
            ClassBase::Generic => true,
            _ => false,
        })
}

/// `value` as python's `repr` spells a float, or without its `.0` as the parts of a complex are
/// spelled: the shortest digits that read back as it, in positional notation from `1e-4` up to
/// `1e16`, otherwise in exponent notation with a signed exponent of at least two digits
fn float_repr(value: f64, add_dot_zero: bool) -> Option<String> {
    if value.is_nan() {
        return Some("nan".to_owned());
    }
    if value.is_infinite() {
        return Some(if value < 0.0 { "-inf" } else { "inf" }.to_owned());
    }
    // `{:e}` gives the shortest digits that round-trip, as `d.ddde<exponent>`
    let scientific = format!("{value:e}");
    let (mantissa, exponent) = scientific.split_once('e')?;
    let exponent: i64 = exponent.parse().ok()?;
    let (sign, mantissa) = match mantissa.strip_prefix('-') {
        Some(mantissa) => ("-", mantissa),
        None => ("", mantissa),
    };
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let point = exponent + 1;
    let length = i64::try_from(digits.len()).ok()?;
    let body = if (-3..=16).contains(&point) {
        if point <= 0 {
            format!("0.{}{digits}", "0".repeat(usize::try_from(-point).ok()?))
        } else if point >= length {
            let zeros = "0".repeat(usize::try_from(point - length).ok()?);
            if add_dot_zero {
                format!("{digits}{zeros}.0")
            } else {
                format!("{digits}{zeros}")
            }
        } else {
            let (whole, fraction) = digits.split_at_checked(usize::try_from(point).ok()?)?;
            format!("{whole}.{fraction}")
        }
    } else {
        let (first, rest) = digits.split_at_checked(1)?;
        let fraction = if rest.is_empty() {
            String::new()
        } else {
            format!(".{rest}")
        };
        let exponent_sign = if exponent < 0 { '-' } else { '+' };
        format!("{first}{fraction}e{exponent_sign}{:02}", exponent.abs())
    };
    Some(format!("{sign}{body}"))
}

/// `complex(re, im)` as python's `repr` spells it, or `None` for a part that is not finite
fn complex_repr(re: f64, im: f64) -> Option<String> {
    if !re.is_finite() || !im.is_finite() {
        return None;
    }
    if re == 0.0 && re.is_sign_positive() {
        return Some(format!("{}j", float_repr(im, false)?));
    }
    let imaginary = float_repr(im, false)?;
    let sign = if imaginary.starts_with('-') { "" } else { "+" };
    Some(format!("({}{sign}{imaginary}j)", float_repr(re, false)?))
}

/// `text` as `_pytest.compat.ascii_escaped` escapes a `str`: python's `unicode_escape` encoding
fn ascii_escaped(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        let code = u32::from(character);
        match character {
            '\\' => escaped.push_str("\\\\"),
            '\t' => escaped.push_str("\\t"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            ' '..='~' => escaped.push(character),
            _ if code < 0x100 => {
                let _ = write!(escaped, "\\x{code:02x}");
            }
            _ if code < 0x10000 => {
                let _ = write!(escaped, "\\u{code:04x}");
            }
            _ => {
                let _ = write!(escaped, "\\U{code:08x}");
            }
        }
    }
    escaped
}

/// `bytes` as `_pytest.compat.ascii_escaped` escapes them: decoded as ascii with each other byte
/// replaced by `\xNN`, then each control character escaped
fn ascii_escaped_bytes(bytes: &[u8]) -> String {
    let mut escaped = String::with_capacity(bytes.len());
    for byte in bytes {
        match byte {
            b'\t' => escaped.push_str("\\t"),
            b'\n' => escaped.push_str("\\n"),
            b'\r' => escaped.push_str("\\r"),
            0x20..=0x7e => escaped.push(char::from(*byte)),
            _ => {
                let _ = write!(escaped, "\\x{byte:02x}");
            }
        }
    }
    escaped
}

fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut text, byte| {
            let _ = write!(text, "{byte:02x}");
            text
        })
}

#[cfg(test)]
mod tests {
    use super::{ascii_escaped, ascii_escaped_bytes, complex_repr, float_repr};

    /// each against what python 3.15 prints for it
    #[test]
    fn spells_floats_as_python_does() {
        for (value, spelled) in [
            (1.5, "1.5"),
            (-0.0, "-0.0"),
            (10.0, "10.0"),
            (1e10, "10000000000.0"),
            (1e15, "1000000000000000.0"),
            (1e16, "1e+16"),
            (1e100, "1e+100"),
            (2.5e-7, "2.5e-07"),
            (0.0001, "0.0001"),
            (0.00001, "1e-05"),
            (123.456, "123.456"),
            (0.1, "0.1"),
            (1.0 / 3.0, "0.3333333333333333"),
            (f64::INFINITY, "inf"),
        ] {
            assert_eq!(float_repr(value, true).as_deref(), Some(spelled), "{value}");
        }
        for (re, im, spelled) in [
            (0.0, 1.0, "1j"),
            (0.0, 10.0, "10j"),
            (0.0, 1e20, "1e+20j"),
            (0.0, 2.5, "2.5j"),
            (0.0, 0.0, "0j"),
            (0.0, 1e-5, "1e-05j"),
            (3.0, 4.0, "(3+4j)"),
            (-0.0, -1.0, "(-0-1j)"),
        ] {
            assert_eq!(complex_repr(re, im).as_deref(), Some(spelled), "{re} {im}");
        }
    }

    #[test]
    fn escapes_as_pytest_does() {
        assert_eq!(ascii_escaped("é"), "\\xe9");
        assert_eq!(ascii_escaped("日本"), "\\u65e5\\u672c");
        assert_eq!(ascii_escaped("🎉"), "\\U0001f389");
        assert_eq!(
            ascii_escaped("tab\there\n\\\x00\x7f"),
            "tab\\there\\n\\\\\\x00\\x7f"
        );
        assert_eq!(ascii_escaped_bytes(b"by\xff\\\t\x01"), "by\\xff\\\\t\\x01");
    }
}
