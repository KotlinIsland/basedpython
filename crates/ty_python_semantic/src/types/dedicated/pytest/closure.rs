//! the fixture names pytest computes for a test, which it checks `parametrize` marks against
//!
//! `Metafunc.parametrize` fails a name that is not among `Metafunc.fixturenames`
//! (`_validate_if_using_arg_names`). those are the `names_closure` `FixtureManager.getfixtureinfo`
//! computes for the test's function, with what the `pytest_generate_tests` hooks that run before
//! pytest applies the marks add to it (see [`super::generated`]). the closure starts from the names
//! of the autouse fixtures that serve the test, those the configuration's `usefixtures` option
//! gives, the names its `usefixtures` marks give and the names it asks the fixtures for, and takes in every name the fixture found for each of them asks for,
//! looked up from the test (`getfixtureclosure`). pytest does not look up a name a `parametrize`
//! mark passes directly (`_get_direct_parametrize_args`), so what a fixture of that name asks for
//! is not taken in
//!
//! a fixture that asks for its own name asks for the fixture it overrides, the next one pytest finds
//! for the test (`traverse_fixture_closure`), which is the one a lookup from that fixture finds
//!
//! a test pytest collects under several nodes (see [`super::nodes`]) is given the autouse fixtures,
//! `usefixtures` marks and hooks of each, so its marks are checked against the names of any of them
//!
//! [`fixture_closure`] holds every name pytest may compute, or is `None` when they cannot be bounded:
//! a session the checker cannot read, a scope serving the test that may hold an autouse fixture it
//! does not read, a decorator or `pytestmark` that may give the test marks it does not read, a
//! lookup that is undetermined, a fixture whose requests are not known, or a hook that may make the
//! test's item or add any name to `fixturenames`
//!
//! hooks other than those are taken not to change the fixtures a test uses. a hook that receives a
//! collector, such as `pytest_collectstart`, could give it a `usefixtures` mark through `add_marker`,
//! but every hook that receives a node or the configuration has the same powers, and the model reads
//! none of them as changing the fixtures

use ruff_db::parsed::parsed_module;
use ruff_python_ast::name::Name;
use ruff_python_ast::{self as ast};
use rustc_hash::FxHashSet;
use ty_python_core::ProgramFile;
use ty_python_core::definition::{Definition, DefinitionKind};
use ty_python_core::scope::{NodeWithScopeRef, ScopeId};
use ty_python_core::{global_scope, place_table, semantic_index, use_def_map};

use super::arguments::{
    applied_fixture_argument_names, decorators_may_mark, fixture_argument_names,
};
use super::fixtures::{FixtureSearchScope, autouse_fixtures, fixture_function};
use super::generated::{AddedFixtureNames, HookEffects, class_hook_effects, module_hook_effects};
use super::nodes::test_nodes;
use super::plugins::{ITEM_HOOK, PluginScope, implements_hook, session_plugins};
use super::{
    FixtureLookup, is_mark_generator, lookup_fixture, marking_classes_of, parametrize_marker,
    searched_conftests,
};
use crate::Db;
use crate::place::definitions::DefinitionResolution;
use crate::types::infer::original_class_type;
use crate::types::{
    FunctionType, ProgramEnvironment, definition_expression_type, infer_definition_types,
};

/// the name anyio's `pytest_pycollect_makeitem` has a coroutine test use
pub(super) const ANYIO_BACKEND: &str = "anyio_backend";

/// every name pytest may check a `parametrize` mark of `test` against, or `None` when they cannot
/// be bounded (see the module docs)
#[salsa::tracked(
    returns(as_deref),
    cycle_initial = |_, _, _, _| None,
    heap_size = ruff_memory_usage::heap_size,
)]
pub(super) fn fixture_closure<'db>(
    db: &'db dyn Db,
    test: FunctionType<'db>,
) -> Option<Box<[Name]>> {
    // pytest checks the marks of the test collected under each node against the names it computes
    // there, so a name any node's closure holds may be used
    let mut closure: Vec<Name> = Vec::new();
    for node in test_nodes(db, test.definition(db)) {
        for name in closure_at(db, test, node.module, &node.classes)? {
            if !closure.contains(&name) {
                closure.push(name);
            }
        }
    }
    Some(closure.into_boxed_slice())
}

/// the names pytest computes for `test` collected from `file` under `classes`, or `None` when they
/// cannot be bounded
fn closure_at<'db>(
    db: &'db dyn Db,
    test: FunctionType<'db>,
    file: ProgramFile<'db>,
    classes: &[Definition<'db>],
) -> Option<Vec<Name>> {
    let env = &ProgramEnvironment::from_file(test.program_file(db));
    let sessions = session_plugins(db, file);
    if let Some(reason) = sessions.iter().find_map(|session| session.unreadable()) {
        tracing::debug!("the fixture closure of a test is unknown: {reason}");
        return None;
    }
    let conftests: Vec<ProgramFile<'db>> = searched_conftests(db, file)
        .iter()
        .map(|(conftest, _)| *conftest)
        .collect();

    let mut initial: Vec<Name> = Vec::new();
    for scope in serving_scopes(db, classes, file, &conftests, sessions)? {
        initial.extend(autouse_fixtures(db, scope)?);
    }
    for session in sessions {
        initial.extend(session.usefixtures()?.iter().cloned());
    }
    initial.extend(usefixtures_names(db, env, test, file, classes)?);
    initial.extend(fixture_argument_names(db, test)?.iter().cloned());

    if conftests
        .iter()
        .any(|conftest| implements_hook(db, PluginScope::Module(*conftest), ITEM_HOOK))
    {
        return None;
    }
    for session in sessions {
        let hooks = session.item_hooks();
        if hooks.other {
            return None;
        }
        if hooks.anyio && is_async(db, test) {
            initial.push(Name::new_static(ANYIO_BACKEND));
        }
    }

    // a name a hook adds joins the names pytest checks, but the fixtures it asks for do not
    let mut closure = added_fixture_names(db, classes, file, &conftests, sessions)?;
    let ignored = certainly_direct_names(db, test, classes);
    let mut seen: FxHashSet<(Name, Definition<'db>)> = FxHashSet::default();
    let mut pending: Vec<(Name, FunctionType<'db>)> =
        initial.into_iter().map(|name| (name, test)).collect();
    while let Some((name, requester)) = pending.pop() {
        if !seen.insert((name.clone(), requester.definition(db))) {
            continue;
        }
        if !closure.contains(&name) {
            closure.push(name.clone());
        }
        if ignored.contains(&name) {
            continue;
        }
        match lookup_fixture(db, requester, &name) {
            FixtureLookup::Found(fixtures) => {
                for (fixture, _) in fixtures {
                    let (requests, function) = fixture_requests(db, *fixture)?;
                    for request in requests {
                        if request == name {
                            pending.push((request, function?));
                        } else {
                            pending.push((request, test));
                        }
                    }
                }
            }
            FixtureLookup::Request | FixtureLookup::Missing => {}
            FixtureLookup::Undetermined => return None,
        }
    }
    Some(closure)
}

/// the scopes whose autouse fixtures serve `test`: the classes it is defined in, its module, the
/// `conftest.py` files that may apply to it and the plugins of every session that may run it
fn serving_scopes<'db>(
    db: &'db dyn Db,
    classes: &[Definition<'db>],
    file: ProgramFile<'db>,
    conftests: &[ProgramFile<'db>],
    sessions: &[super::plugins::SessionPlugins<'db>],
) -> Option<Vec<FixtureSearchScope<'db>>> {
    let mut scopes = Vec::new();
    for class in classes {
        scopes.push(FixtureSearchScope::Class(original_class_type(db, *class)?));
    }
    scopes.push(FixtureSearchScope::Scope(global_scope(db, file)));
    for conftest in conftests {
        scopes.push(FixtureSearchScope::Scope(global_scope(db, *conftest)));
    }
    for plugin in sessions
        .iter()
        .flat_map(super::plugins::SessionPlugins::groups)
        .flatten()
    {
        let scope = plugin.search_scope(db);
        if !scopes.contains(&scope) {
            scopes.push(scope);
        }
    }
    Some(scopes)
}

/// what the fixture `definition` declares asks for, with the function to look up from for what it
/// overrides, or `None` when that is not known
fn fixture_requests<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
) -> Option<(Box<[Name]>, Option<FunctionType<'db>>)> {
    match definition.kind(db) {
        DefinitionKind::Function(_) => {
            let function = infer_definition_types(db, definition).function_type(definition)?;
            Some((fixture_argument_names(db, function)?.into(), Some(function)))
        }
        DefinitionKind::Assignment(_) => {
            let function = fixture_function(db, definition)?;
            Some((applied_fixture_argument_names(db, function)?, None))
        }
        _ => None,
    }
}

/// whether `test` is a coroutine function, as an `async def` with no decorator but marks, a
/// `staticmethod`, a `classmethod` or a `unittest.mock` patch is
fn is_async<'db>(db: &'db dyn Db, test: FunctionType<'db>) -> bool {
    let module = parsed_module(db, test.python_file(db)).load(db);
    test.node(db, test.file(db), &module).is_async
}

/// the names the `usefixtures` marks of `test` give it, or `None` when it may have marks that are
/// not read: from a decorator other than a mark, a `staticmethod`, a `classmethod` or a patch, a
/// class decorator other than a mark, or a `pytestmark` holding something other than marks
fn usefixtures_names<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    test: FunctionType<'db>,
    file: ProgramFile<'db>,
    classes: &[Definition<'db>],
) -> Option<Vec<Name>> {
    if decorators_may_mark(db, test.definition(db)) {
        return None;
    }
    let definition = test.definition(db);
    let module = parsed_module(db, test.python_file(db)).load(db);
    let mut names = Vec::new();
    for decorator in &test.node(db, test.file(db), &module).decorator_list {
        match mark_usefixtures(db, env, definition, &decorator.expression) {
            MarkUses::Names(used) => names.extend(used),
            // what `decorators_may_mark` lets through that is not a mark gives no mark
            MarkUses::NotAMark => {}
            MarkUses::Unread => return None,
        }
    }
    for class in marking_classes_of(db, classes)? {
        let DefinitionKind::Class(class_ref) = class.kind(db) else {
            return None;
        };
        let module = parsed_module(db, class.python_file(db)).load(db);
        let class_node = class_ref.node(&module);
        for decorator in &class_node.decorator_list {
            names.extend(mark_usefixtures(db, env, class, &decorator.expression).names()?);
        }
        let body = semantic_index(db, class.program_file(db))
            .node_scope(NodeWithScopeRef::Class(class_node))
            .to_scope_id(db, class.program_file(db));
        names.extend(pytestmark_usefixtures(db, env, body)?);
    }
    names.extend(pytestmark_usefixtures(db, env, global_scope(db, file))?);
    Some(names)
}

/// what the names a mark has a test use are
pub(super) enum MarkUses {
    /// the expression is not a mark
    NotAMark,
    Names(Vec<Name>),
    /// a `usefixtures` mark whose names are not literal
    Unread,
}

impl MarkUses {
    /// the names, or `None` when they are not known or the expression is not a mark
    pub(super) fn names(self) -> Option<Vec<Name>> {
        match self {
            Self::Names(names) => Some(names),
            Self::NotAMark | Self::Unread => None,
        }
    }
}

/// the names the mark `expression` makes in the scope of `definition` has a test use
pub(super) fn mark_usefixtures<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    definition: Definition<'db>,
    expression: &ast::Expr,
) -> MarkUses {
    let (callee, arguments) = match expression {
        ast::Expr::Call(call) => (call.func.as_ref(), Some(&call.arguments)),
        expression => (expression, None),
    };
    let Some(mark) = callee.as_attribute_expr().filter(|mark| {
        is_mark_generator(
            db,
            env,
            definition_expression_type(db, definition, mark.value.as_ref()),
        )
    }) else {
        return MarkUses::NotAMark;
    };
    if mark.attr.as_str() != "usefixtures" {
        return MarkUses::Names(Vec::new());
    }
    // `_getusefixturesnames` takes the mark's positional arguments
    arguments
        .map_or(&[][..], |arguments| &arguments.args)
        .iter()
        .map(|argument| {
            argument
                .as_string_literal_expr()
                .map(|literal| Name::new(literal.value.to_str()))
        })
        .collect::<Option<Vec<_>>>()
        .map_or(MarkUses::Unread, MarkUses::Names)
}

/// the names the `usefixtures` marks of the `pytestmark` a module or class body binds give, or
/// `None` when it may hold anything but marks whose names are read
pub(super) fn pytestmark_usefixtures<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    scope: ScopeId<'db>,
) -> Option<Vec<Name>> {
    let table = place_table(db, scope);
    let Some(symbol) = table
        .symbol_id("pytestmark")
        .filter(|symbol| table.symbol(*symbol).is_bound())
    else {
        return Some(Vec::new());
    };
    let resolution = DefinitionResolution::from_bindings(
        db,
        use_def_map(db, scope).end_of_scope_symbol_bindings(symbol),
    );
    let [marks] = resolution.definitions() else {
        return None;
    };
    let module = parsed_module(db, marks.python_file(db)).load(db);
    let value = super::plugins::assigned_value(db, *marks, &module)?;
    let elements = match value {
        ast::Expr::List(list) => list.elts.as_slice(),
        ast::Expr::Tuple(tuple) => tuple.elts.as_slice(),
        mark => std::slice::from_ref(mark),
    };
    let mut names = Vec::new();
    for mark in elements {
        names.extend(mark_usefixtures(db, env, *marks, mark).names()?);
    }
    Some(names)
}

/// the names a `parametrize` mark of `test`, or of a class it is defined in, certainly passes
/// directly, which pytest does not look up among the fixtures
fn certainly_direct_names<'db>(
    db: &'db dyn Db,
    test: FunctionType<'db>,
    classes: &[Definition<'db>],
) -> FxHashSet<Name> {
    let env = &ProgramEnvironment::from_file(test.program_file(db));
    let definition = test.definition(db);
    let module = parsed_module(db, test.python_file(db)).load(db);
    let mut names: FxHashSet<Name> = test
        .node(db, test.file(db), &module)
        .decorator_list
        .iter()
        .filter_map(|decorator| parametrize_marker(db, env, definition, decorator))
        .flat_map(super::ParametrizeMarker::certainly_direct_names)
        .collect();
    for class in marking_classes_of(db, classes).into_iter().flatten() {
        let DefinitionKind::Class(class_ref) = class.kind(db) else {
            continue;
        };
        let module = parsed_module(db, class.python_file(db)).load(db);
        names.extend(
            class_ref
                .node(&module)
                .decorator_list
                .iter()
                .filter_map(|decorator| parametrize_marker(db, env, class, decorator))
                .flat_map(super::ParametrizeMarker::certainly_direct_names),
        );
    }
    names
}

/// the names the `pytest_generate_tests` hooks that run for `test` add to `metafunc.fixturenames`,
/// or `None` when they may add any: the hooks of its module, of its class, of the `conftest.py`
/// files that may apply to it and of the plugins of every session that may run it
fn added_fixture_names<'db>(
    db: &'db dyn Db,
    classes: &[Definition<'db>],
    file: ProgramFile<'db>,
    conftests: &[ProgramFile<'db>],
    sessions: &[super::plugins::SessionPlugins<'db>],
) -> Option<Vec<Name>> {
    let mut effects: Vec<&HookEffects> = Vec::new();
    let modules = std::iter::once(file)
        .chain(conftests.iter().copied())
        .chain(sessions.iter().flat_map(|session| session.files(db)));
    for module in modules {
        effects.extend(module_hook_effects(db, module));
    }
    let class_effects = match classes.first() {
        Some(class) => class_hook_effects(db, original_class_type(db, *class)?),
        None => None,
    };
    effects.extend(class_effects.as_ref());

    let mut names = Vec::new();
    for effect in effects {
        match &effect.added {
            AddedFixtureNames::Names(added) => {
                for name in added {
                    if !names.contains(name) {
                        names.push(name.clone());
                    }
                }
            }
            AddedFixtureNames::Any => return None,
        }
    }
    Some(names)
}
