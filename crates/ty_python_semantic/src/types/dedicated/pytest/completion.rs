//! the fixtures a name being written may ask for, which completion offers
//!
//! pytest fills a parameter of a test or a fixture from the fixture of its name, and reads a name
//! from a string in three places: a `usefixtures` mark, a `request.getfixturevalue` call and the
//! names a `parametrize` mark passes to fixtures (`indirect`)
//!
//! ```py
//! @pytest.mark.usefixtures("<here>")
//! @pytest.mark.parametrize("<here>", [1], indirect=True)
//! def test_query(<here>, request):
//!     request.getfixturevalue("<here>")
//! ```
//!
//! the names offered are those the scopes the request is looked up in expose a fixture under, and
//! each is kept, with its type, only where the lookup the checker types requests by finds a fixture
//! for it (see [`super::lookup_fixture`]), so a nearer fixture's type is the one offered for a name
//! a farther one has too

use ruff_db::parsed::parsed_module;
use ruff_python_ast::name::Name;
use ruff_python_ast::statement_visitor::StatementVisitor;
use ruff_python_ast::{self as ast, StringLikePart};
use ruff_python_stdlib::identifiers::is_identifier;
use ruff_python_stdlib::keyword::is_keyword;
use ruff_text_size::{Ranged, TextRange, TextSize};
use ty_module_resolver::KnownModule;
use ty_python_core::definition::Definition;
use ty_python_core::{ProgramFile, global_scope, semantic_index};

use super::arguments::{ParameterSlot, fills_parameter};
use super::fixtures::{FixtureSearchScope, enclosing_classes, exposed_names};
use super::literal_requests::{
    FixtureString, FunctionCollector, LookupKey, StringRequester, fixture_strings,
};
use super::nodes::{fixture_nodes, test_nodes};
use super::plugins::{SessionPlugins, session_plugins};
use super::{
    FixtureResolution, ParametrizedNames, lookup_fixture, may_use_fixture_name, parametrize_marker,
    parametrized_names, passed_type, resolution_of, searched_conftests, values,
};
use crate::place::{Place, known_module_symbol};
use crate::types::dedicated::role::{FunctionFrameworkRole, function_framework_role};
use crate::types::infer::{infer_definition_types, original_class_type};
use crate::types::{FunctionType, ProgramEnvironment, Type, UnionType};
use crate::{Db, FxIndexMap, FxIndexSet};

/// a fixture a name being written may ask for
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixtureCompletion<'db> {
    pub name: Name,
    /// what the parameter of this name is given, when every fixture it may resolve to says
    pub ty: Option<Type<'db>>,
    /// the function that declares the fixture, the first of several equally viable ones. `None`
    /// for pytest's own `request`, and where no lookup finds which fixture it is
    pub fixture: Option<Definition<'db>>,
}

/// the fixtures a parameter of the function `function` defines may ask for, when it is one pytest
/// fills from a fixture: a parameter of a test or a fixture that can be passed by keyword and has
/// no default, which is not the receiver of a method or filled by a `mock.patch` decorator, and for
/// a test the names its `parametrize` marks pass it directly, with the type of their values. only
/// the names `wanted` takes are looked up
pub fn fixture_parameter_completions<'db>(
    db: &'db dyn Db,
    function: Definition<'db>,
    slot: ParameterSlot,
    wanted: impl Fn(&str) -> bool,
) -> Vec<FixtureCompletion<'db>> {
    let Some(function) = infer_definition_types(db, function).function_type(function) else {
        return Vec::new();
    };
    if !fills_parameter(db, function, slot) {
        return Vec::new();
    }
    let mut completions = function_completions(db, function, |name| wanted(name.as_str()));
    // a name a `parametrize` mark of a test passes it directly is one of its parameters
    if function_framework_role(db, function) == Some(FunctionFrameworkRole::PytestTest) {
        let env = ProgramEnvironment::from_file(function.program_file(db));
        let definition = function.definition(db);
        for name in values::direct_names(db, definition) {
            // pytest refuses to parametrize `request`, and a parameter is named by an identifier
            if !wanted(name.as_str())
                || name == "request"
                || !is_identifier(name.as_str())
                || is_keyword(name.as_str())
            {
                continue;
            }
            completions.retain(|completion| completion.name != *name);
            let ty = match values::direct_values(db, definition, name) {
                Some(values::DirectValues::Read(values)) => {
                    passed_type(db, &env, values.iter().map(|value| value.ty))
                }
                Some(values::DirectValues::Unread) | None => None,
            };
            completions.push(FixtureCompletion {
                name: name.clone(),
                ty,
                fixture: None,
            });
        }
    }
    completions
}

/// the fixtures a string asks for, with the range of the name being written in it
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixtureStringCompletions<'db> {
    /// the name's text from its start to the cursor
    pub typed: TextRange,
    pub completions: Vec<FixtureCompletion<'db>>,
}

/// the fixtures the string `string` of `file`, with the cursor at `offset`, may name, or `None`
/// where pytest reads no fixture name from it: an argument of a `usefixtures` mark, of a
/// `request.getfixturevalue` call (see [`super::literal_fixture_requests`]), or the `argnames` of
/// a test's `parametrize` mark that passes the names to the fixtures, where the name around the
/// cursor is completed. a name the mark's other strings, or its other `argnames`, already give is
/// not offered again
pub fn fixture_string_completions<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    string: &ast::ExprStringLiteral,
    offset: TextSize,
) -> Option<FixtureStringCompletions<'db>> {
    let [part] = string.value.as_slice() else {
        return None;
    };
    let content = StringLikePart::String(part).content_range();
    if !content.contains_inclusive(offset) {
        return None;
    }
    if let Some(string) = fixture_strings(db, file).get(&content) {
        return Some(FixtureStringCompletions {
            typed: TextRange::new(content.start(), offset),
            completions: requested_completions(db, file, string),
        });
    }
    indirect_completions(db, file, string, part, content, offset)
}

/// the fixtures the string `string` of `file` may name, for every test or fixture it is looked up
/// for, less the names the other strings of its mark give
fn requested_completions<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    string: &FixtureString<'db>,
) -> Vec<FixtureCompletion<'db>> {
    // a class's or a module's mark is looked up for each test it applies to, and every name is
    // looked up once for the tests that find the same for it
    let mut groups: FxIndexMap<LookupKey<'db>, Vec<&StringRequester<'db>>> = FxIndexMap::default();
    for requester in &string.requesters {
        groups
            .entry(requester.lookup_key(db))
            .or_default()
            .push(requester);
    }
    let mut completions = Completions::default();
    for requesters in groups.values() {
        let [requester, ..] = requesters.as_slice() else {
            continue;
        };
        let function = requester.function();
        let env = ProgramEnvironment::from_file(function.program_file(db));
        let request_file = env.program_file_of(db, function.file(db));
        let parametrized: Vec<&ParametrizedNames> = requesters
            .iter()
            .map(|requester| parametrized_names(db, requester.function()))
            .collect();
        let names = match requester {
            StringRequester::Marked(_, node) => {
                let mut scopes = FxIndexSet::default();
                node_scopes(db, node.module, &node.classes, &mut scopes);
                scope_names(db, scopes)
            }
            StringRequester::Called(function) => function_names(db, *function),
        };
        for name in names {
            // a name is looked up unless every test's `parametrize` marks may pass it directly
            if string.others.contains(&name)
                || parametrized
                    .iter()
                    .all(|parametrized| parametrized.may_pass(&name))
            {
                continue;
            }
            let lookup = requester.lookup(db, &name);
            completions.add(name, resolution_of(db, &env, request_file, &lookup));
        }
    }
    completions.finish(db, &ProgramEnvironment::from_file(file))
}

/// the fixtures the `argnames` string `string` of a test's `parametrize` mark may name at `offset`,
/// where the mark passes those names to the fixtures rather than to the test
///
/// ```py
/// @pytest.mark.parametrize("database, <here>", [(1, 2)], indirect=True)
/// @pytest.mark.parametrize(["database", "<here>"], [(1, 2)], indirect=["database", "cache"])
/// ```
fn indirect_completions<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    string: &ast::ExprStringLiteral,
    part: &ast::StringLiteral,
    content: TextRange,
    offset: TextSize,
) -> Option<FixtureStringCompletions<'db>> {
    let env = ProgramEnvironment::from_file(file);
    let module = parsed_module(db, file.python_file(db)).load(db);
    let index = semantic_index(db, file);
    let mut functions = FunctionCollector::default();
    functions.visit_body(module.suite());
    for function in functions.functions {
        let definition = index.expect_single_definition(db, function);
        for decorator in &function.decorator_list {
            let Some(marker) = parametrize_marker(db, &env, definition, decorator) else {
                continue;
            };
            // the name being written, and the mark's other names
            let (typed, others): (TextRange, Vec<Name>) = match marker.argnames {
                // `"database, cache"`: pytest splits the names at the commas and trims each
                ast::Expr::StringLiteral(argnames) if argnames.range() == string.range() => {
                    // the text and the content are the same length only when the string holds
                    // no escape, so that an offset into one is an offset into the other
                    if part.value.len() != content.len().to_usize() {
                        return None;
                    }
                    let cursor = (offset - content.start()).to_usize();
                    let before = &part.value[..cursor];
                    let name_start = before.rfind(',').map_or(0, |comma| comma + 1);
                    let leading =
                        before[name_start..].len() - before[name_start..].trim_start().len();
                    let start = content.start() + TextSize::try_from(name_start + leading).ok()?;
                    (
                        TextRange::new(start, offset),
                        other_argnames(&part.value, cursor),
                    )
                }
                ast::Expr::List(ast::ExprList { elts, .. })
                | ast::Expr::Tuple(ast::ExprTuple { elts, .. })
                    if elts.iter().any(|element| element.range() == string.range()) =>
                {
                    let others = elts
                        .iter()
                        .filter(|element| element.range() != string.range())
                        .filter_map(ast::Expr::as_string_literal_expr)
                        .map(|element| Name::new(element.value.to_str().trim()))
                        .collect();
                    (TextRange::new(content.start(), offset), others)
                }
                _ => continue,
            };
            let function_type = infer_definition_types(db, definition).function_type(definition)?;
            if function_framework_role(db, function_type) != Some(FunctionFrameworkRole::PytestTest)
            {
                return None;
            }
            // pytest fails a name another `parametrize` mark of the test passes too
            let mut stacked: Vec<&Name> = Vec::new();
            for marks in values::test_marks(db, definition) {
                for mark in &marks.marks {
                    if mark.definition != definition
                        || mark.expression != decorator.expression.range()
                    {
                        stacked.extend(mark.names());
                    }
                }
            }
            // pytest fails a name passed to a fixture the test does not use
            let mut completions = function_completions(db, function_type, |name| {
                !others.contains(name)
                    && !stacked.contains(&name)
                    && marker.passes_indirectly(name) == Some(true)
                    && may_use_fixture_name(db, function_type, name)
            });
            // a name passed directly is one of the test's parameters, other than `request`, which
            // pytest refuses to parametrize
            for parameter in function.parameters.iter_non_variadic_params() {
                let name = &parameter.parameter.name;
                if others.contains(&name.id)
                    || stacked.contains(&&name.id)
                    || name.id == "request"
                    || marker.passes_indirectly(&name.id) != Some(false)
                    || !fills_parameter(db, function_type, ParameterSlot::Named(name.range))
                    || completions
                        .iter()
                        .any(|completion| completion.name == name.id)
                {
                    continue;
                }
                completions.push(FixtureCompletion {
                    name: name.id.clone(),
                    ty: None,
                    fixture: None,
                });
            }
            return Some(FixtureStringCompletions { typed, completions });
        }
    }
    None
}

/// the names of the `argnames` string `argnames` other than the one around the byte offset
/// `cursor`, each split at the commas and trimmed, as pytest reads them
fn other_argnames(argnames: &str, cursor: usize) -> Vec<Name> {
    let mut start = 0;
    let mut others = Vec::new();
    for segment in argnames.split(',') {
        let name = segment.trim();
        let name_start = start + segment.len() - segment.trim_start().len();
        if !name.is_empty() && !(name_start..=name_start + name.len()).contains(&cursor) {
            others.push(Name::new(name));
        }
        start += segment.len() + 1;
    }
    others
}

/// the fixtures a request `function` makes may resolve to, of those whose names `keep` takes
fn function_completions<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
    keep: impl Fn(&Name) -> bool,
) -> Vec<FixtureCompletion<'db>> {
    let env = ProgramEnvironment::from_file(function.program_file(db));
    let request_file = env.program_file_of(db, function.file(db));
    let parametrized = parametrized_names(db, function);
    let mut completions = Completions::default();
    for name in function_names(db, function) {
        // a name a `parametrize` mark may pass directly is not looked up
        if parametrized.may_pass(&name) || !keep(&name) {
            continue;
        }
        let resolution = resolution_of(db, &env, request_file, lookup_fixture(db, function, &name));
        completions.add(name, resolution);
    }
    completions.finish(db, &env)
}

/// the names a request `function` makes is looked up among: those exposed by the scopes of every
/// node it is looked up for (see [`super::lookup_fixture`]) and of where it is declared, and
/// pytest's own `request`, where there is a pytest to make it
fn function_names<'db>(db: &'db dyn Db, function: FunctionType<'db>) -> FxIndexSet<Name> {
    let definition = function.definition(db);
    // the nodes of a test inherited by many classes share their modules, conftests and plugins
    let mut scopes = FxIndexSet::default();
    let classes: Vec<Definition<'db>> = enclosing_classes(db, definition).collect();
    node_scopes(db, function.program_file(db), &classes, &mut scopes);
    match function_framework_role(db, function) {
        Some(FunctionFrameworkRole::PytestTest) => {
            for (node, _) in test_nodes(db, definition) {
                node_scopes(db, node.module, &node.classes, &mut scopes);
            }
        }
        Some(FunctionFrameworkRole::PytestFixture) => {
            for (node, _) in fixture_nodes(db, definition) {
                node_scopes(db, node.module, &node.classes, &mut scopes);
            }
        }
        Some(FunctionFrameworkRole::Composable) | None => {}
    }
    let mut names = FxIndexSet::default();
    let env = ProgramEnvironment::from_file(function.program_file(db));
    if matches!(
        known_module_symbol(db, &env, KnownModule::PytestFixtures, "FixtureRequest").place,
        Place::Defined(_)
    ) {
        names.insert(Name::new_static("request"));
    }
    names.extend(scope_names(db, scopes));
    names
}

/// adds the scopes a test collected from `module` under `classes` looks fixtures up in to
/// `scopes`: each class, the module, its conftests and the plugins of its sessions
fn node_scopes<'db>(
    db: &'db dyn Db,
    module: ProgramFile<'db>,
    classes: &[Definition<'db>],
    scopes: &mut FxIndexSet<FixtureSearchScope<'db>>,
) {
    scopes.extend(
        classes
            .iter()
            .filter_map(|class| original_class_type(db, *class))
            .map(FixtureSearchScope::Class),
    );
    scopes.insert(FixtureSearchScope::Scope(global_scope(db, module)));
    for (conftest, _) in searched_conftests(db, module) {
        scopes.insert(FixtureSearchScope::Scope(global_scope(db, *conftest)));
    }
    for plugin in session_plugins(db, module)
        .iter()
        .flat_map(SessionPlugins::groups)
        .flatten()
    {
        scopes.insert(plugin.search_scope(db));
    }
}

/// the names `scopes` expose fixtures under
fn scope_names<'db>(
    db: &'db dyn Db,
    scopes: FxIndexSet<FixtureSearchScope<'db>>,
) -> FxIndexSet<Name> {
    scopes
        .into_iter()
        .flat_map(|scope| exposed_names(db, scope).cloned())
        .collect()
}

/// the fixtures found for each name, put together over the requests it is looked up for
#[derive(Default)]
struct Completions<'db> {
    found: FxIndexMap<Name, Found<'db>>,
}

struct Found<'db> {
    /// what each lookup provides, or `None` once one does not say
    types: Option<Vec<Type<'db>>>,
    fixture: Option<Definition<'db>>,
}

impl<'db> Completions<'db> {
    fn add(&mut self, name: Name, resolution: FixtureResolution<'db>) {
        let (provided, fixture) = match resolution {
            FixtureResolution::Resolved(resolved) => (resolved.provided_type, resolved.definition),
            // a fixture of the name is exposed, though what pytest finds for it is not known
            FixtureResolution::Undetermined => (None, None),
            FixtureResolution::Missing => return,
        };
        let found = self.found.entry(name).or_insert_with(|| Found {
            types: Some(Vec::new()),
            fixture: None,
        });
        found.fixture = found.fixture.or(fixture);
        match (&mut found.types, provided) {
            (Some(types), Some(provided)) => types.push(provided),
            (types, _) => *types = None,
        }
    }

    fn finish(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Vec<FixtureCompletion<'db>> {
        self.found
            .into_iter()
            .map(|(name, found)| FixtureCompletion {
                name,
                ty: found
                    .types
                    .filter(|types| !types.is_empty())
                    .map(|types| UnionType::from_elements(db, env, types)),
                fixture: found.fixture,
            })
            .collect()
    }
}
