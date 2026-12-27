//! the fixtures a fixture asks for in turn, which pytest sets up while the fixture is still being
//! set up
//!
//! pytest looks a request up against the fixtures it is setting up when the request is made
//! (`FixtureRequest._get_active_fixturedef`): one level of a name is used up for each fixture of
//! that name being set up. so a fixture asked for, directly or through others, by a fixture that
//! overrides another of its name is given the overridden one when it asks for that name, and a
//! fixture asked for by one it asks for in turn takes part in a cycle, which pytest refuses
//!
//! ```py
//! # conftest.py
//! @pytest.fixture
//! def chain(): return 1
//!
//! # test_chain.py
//! @pytest.fixture
//! def helper(chain): return chain  # given the conftest's `chain`, while the module's is set up
//!
//! @pytest.fixture
//! def chain(helper): return "s"
//! ```
//!
//! a request with every fixture of its name being set up already has no level left, and pytest
//! refuses it as a recursive dependency (see [`recursive_request`])

use ruff_db::parsed::parsed_module;
use ruff_python_ast::name::Name;
use ruff_python_ast::visitor::{Visitor, walk_expr};
use ruff_python_ast::{self as ast};
use rustc_hash::{FxHashMap, FxHashSet};
use ty_python_core::definition::{Definition, DefinitionKind};
use ty_python_core::{ProgramFile, SemanticIndex, place_table, semantic_index};

use super::arguments::fixture_argument_names;
use super::fixtures::{
    binds_receiver, enclosing_classes, exposed_fixtures, fixture_declaration, fixture_function,
};
use super::nodes::{CollectionNode, DirectNames, fixture_nodes};
use super::plugins::{PluginScope, SessionPlugins, session_plugins};
use super::{
    FixtureLookup, Requester, is_installed, is_test_file, lookup_in_scopes,
    may_be_supplied_otherwise, overridden_fixture, searched_conftests,
};
use crate::types::FunctionType;
use crate::types::ProgramEnvironment;
use crate::types::dedicated::role::{FunctionFrameworkRole, function_framework_role};
use crate::types::definition_resolution::visible_definitions_for_name;
use crate::{Db, FxIndexMap, FxIndexSet};

/// the names the fixture `fixture` declares may ask pytest for as it is set up: each name its `def`
/// declares a parameter by, and each name it passes `request.getfixturevalue` as a string. `None`
/// where it may ask for any name: it is declared other than by a `def`, or its `request` is used
/// other than to read an attribute of it or to call its `getfixturevalue` with a string
///
/// it is read off the `def` as written: what the function's type says is not asked for, as that
/// may infer the bodies of the fixtures whose requests are being looked up. the receiver of a
/// method is left out: pytest calls the method bound to the instance of the class it collects
/// tests under. a class registered as a plugin may be registered itself, leaving the method
/// unbound so that pytest asks for the receiver too, which the reading of its signature leaves out
/// as well (see [`fixture_argument_names`])
#[salsa::tracked(returns(as_deref), heap_size = ruff_memory_usage::heap_size)]
pub(super) fn asked_names<'db>(db: &'db dyn Db, fixture: Definition<'db>) -> Option<Box<[Name]>> {
    let _home = super::project::HomeComputation::enter("pytest::chains::asked_names");
    let DefinitionKind::Function(function) = fixture.kind(db) else {
        return None;
    };
    let file = fixture.program_file(db);
    let module = parsed_module(db, fixture.python_file(db)).load(db);
    let node = function.node(&module);
    let parameters = &node.parameters;
    let receiver = binds_receiver(db, fixture, node)
        && !(parameters.posonlyargs.is_empty() && parameters.args.is_empty());
    let mut names: Vec<Name> = parameters
        .iter_non_variadic_params()
        .skip(usize::from(receiver))
        .map(|parameter| parameter.parameter.name.id.clone())
        .collect();
    if !names.iter().any(|name| name == "request") {
        return Some(names.into_boxed_slice());
    }
    let index = semantic_index(db, file);
    let parameter = node
        .parameters
        .iter_non_variadic_params()
        .find(|parameter| parameter.parameter.name.as_str() == "request")?;
    let mut uses = RequestUses {
        db,
        index,
        file,
        parameter: index.expect_single_definition(db, &parameter.parameter),
        names: Vec::new(),
        any: false,
    };
    for statement in &node.body {
        uses.visit_stmt(statement);
    }
    if uses.any {
        return None;
    }
    names.extend(uses.names);
    Some(names.into_boxed_slice())
}

/// the uses of a fixture's `request` parameter, in its body and the scopes within it
struct RequestUses<'a, 'db> {
    db: &'db dyn Db,
    index: &'a SemanticIndex<'db>,
    file: ProgramFile<'db>,
    parameter: Definition<'db>,
    /// the names it passes `getfixturevalue` as strings
    names: Vec<Name>,
    /// whether it is used otherwise
    any: bool,
}

impl RequestUses<'_, '_> {
    /// whether `name` may be the `request` parameter
    fn is_parameter(&self, name: &ast::ExprName) -> bool {
        if name.id != "request" {
            return false;
        }
        let Some(scope) = self
            .index
            .try_expression_scope_id(&ast::ExprRef::Name(name))
        else {
            return true;
        };
        visible_definitions_for_name(self.db, scope.to_scope_id(self.db, self.file), "request")
            .contains(&self.parameter)
    }
}

impl<'ast> Visitor<'ast> for RequestUses<'_, '_> {
    fn visit_expr(&mut self, expression: &'ast ast::Expr) {
        match expression {
            ast::Expr::Call(call)
                if let ast::Expr::Attribute(attribute) = &*call.func
                    && attribute.attr.as_str() == "getfixturevalue"
                    && let ast::Expr::Name(receiver) = &*attribute.value
                    && self.is_parameter(receiver) =>
            {
                match call
                    .arguments
                    .find_argument_value("argname", 0)
                    .and_then(ast::Expr::as_string_literal_expr)
                {
                    Some(literal) => self.names.push(Name::new(literal.value.to_str())),
                    None => self.any = true,
                }
                for argument in &call.arguments.args {
                    self.visit_expr(argument);
                }
                for keyword in &call.arguments.keywords {
                    self.visit_expr(&keyword.value);
                }
            }
            // reading an attribute of the request sets no fixture up, `getfixturevalue` aside
            ast::Expr::Attribute(attribute)
                if let ast::Expr::Name(receiver) = &*attribute.value
                    && self.is_parameter(receiver) =>
            {
                if attribute.attr.as_str() == "getfixturevalue" {
                    self.any = true;
                }
            }
            ast::Expr::Name(name) if self.is_parameter(name) => self.any = true,
            _ => walk_expr(self, expression),
        }
    }
}

/// whether the fixture `from`, asked for for the tests collected under `node`, may ask, itself or
/// through the fixtures it asks for, for the fixture `target`: each name a fixture may ask for is
/// looked up under `node` at every level an override of it reaches
pub(super) fn may_ask_for<'db>(
    db: &'db dyn Db,
    node: &CollectionNode<'db>,
    from: Definition<'db>,
    target: Definition<'db>,
) -> bool {
    may_ask(db, node, from, Asked::Fixture(target))
}

/// whether the fixture `from`, asked for for the tests collected under `node`, may ask, itself or
/// through the fixtures it asks for, for the name `target` (see [`may_ask_for`])
pub(super) fn may_ask_for_name<'db>(
    db: &'db dyn Db,
    node: &CollectionNode<'db>,
    from: Definition<'db>,
    target: &Name,
) -> bool {
    may_ask(db, node, from, Asked::Name(target))
}

/// what [`may_ask`] looks for among the requests
#[derive(Clone, Copy)]
enum Asked<'a, 'db> {
    Fixture(Definition<'db>),
    Name(&'a Name),
}

fn may_ask<'db>(
    db: &'db dyn Db,
    node: &CollectionNode<'db>,
    from: Definition<'db>,
    target: Asked<'_, 'db>,
) -> bool {
    let env = ProgramEnvironment::from_file(node.module);
    let modules: Vec<_> = std::iter::once((node.module, true))
        .chain(searched_conftests(db, node.module).iter().copied())
        .collect();
    let mut seen: FxHashSet<Definition<'db>> = FxHashSet::default();
    let mut fixtures = vec![from];
    while let Some(fixture) = fixtures.pop() {
        if !seen.insert(fixture) {
            continue;
        }
        let Some(names) = asked_names(db, fixture) else {
            return true;
        };
        for name in names {
            if let Asked::Name(target) = target
                && name == target
            {
                return true;
            }
            let mut lookups = vec![lookup_in_scopes(
                db,
                &env,
                node.module,
                &node.classes,
                &modules,
                0,
                None,
                name,
                None,
            )];
            let mut levels: FxHashSet<Definition<'db>> = FxHashSet::default();
            while let Some(lookup) = lookups.pop() {
                match lookup {
                    FixtureLookup::Undetermined(_) => return true,
                    FixtureLookup::Missing | FixtureLookup::Request => {}
                    FixtureLookup::Found(found) => {
                        for (asked, _) in found {
                            if let Asked::Fixture(target) = target
                                && asked == target
                            {
                                return true;
                            }
                            if !levels.insert(asked) {
                                continue;
                            }
                            fixtures.push(asked);
                            // the one it overrides, which it is given when it asks for its name
                            if let Some(overridden) = overridden_fixture(db, node, asked, name) {
                                lookups.push(overridden);
                            }
                        }
                    }
                }
            }
        }
    }
    false
}

/// the fixtures `fixture` runs through when it asks for `name`, back to itself, where pytest refuses
/// that request as a recursive dependency however a test that may use the fixture comes to set it
/// up: the names of the fixtures in turn, starting at `fixture`'s own and ending at it again, which
/// is only its own name, twice, where it asks for itself with nothing of its name further out to
/// override
///
/// pytest gives a request of a name the fixture of that name one level further out for each one
/// being set up already (see the module docs), and refuses it where there is none. a set of
/// fixtures each of which asks for its own name with nothing further out, or asks for a name whose
/// every fixture is in the set, never finishes being set up: whichever of them would finish first
/// waits on another of them, as a name that is set up already is one of them. so a test that sets
/// one up fails with that error, at the request that leads back to the fixture of the set it asked
/// for first. which that is depends on the test, so every request on a cycle of the set is
/// reported, and a request that only leads into the set from outside is not
///
/// this holds for the tests collected under every node that may use the fixture, or where none
/// does, for one collected where it is declared, as [`super::lookup_fixture`] looks a request up. a
/// request whose fixtures are not all read, such as one a mark or a hook may parametrize, a
/// plugin's fixture or a fixture whose parameters are not known, takes no part in the set. a
/// fixture of a module that is neither a test module nor a `conftest.py` serves tests that may
/// override what it asks for, and is not read
pub(super) fn recursive_request<'db>(
    db: &'db dyn Db,
    fixture: FunctionType<'db>,
    name: &Name,
) -> Option<Box<[Name]>> {
    // pytest makes `request` itself, and sets nothing up for it
    if name == "request" || !requests_may_be_recursive(db, fixture) {
        return None;
    }
    let definition = fixture.definition(db);
    let file = definition.program_file(db);
    let mut nodes: Vec<(CollectionNode<'db>, DirectNames)> = fixture_nodes(db, definition).to_vec();
    if nodes.is_empty() {
        let classes: Box<[Definition<'db>]> = enclosing_classes(db, definition).collect();
        nodes.push((
            CollectionNode {
                module: file,
                bindings: classes.clone(),
                classes,
                open: false,
            },
            DirectNames::default(),
        ));
    }
    let mut cycle = None;
    for (node, direct) in nodes {
        let graph = request_graph(db, RequestNode::new(db, node, direct));
        let found = graph.cycle(definition, name)?;
        cycle.get_or_insert(found);
    }
    cycle
}

/// whether one of `fixtures`, asked for by `asking` for a test of `node`, may finish being set up
/// while `asking` and each of `outer`, which asked for it in turn, are being set up. pytest refuses
/// a request that leads back to a name whose every fixture is being set up, so a fixture that
/// cannot be set up without one gives `asking` nothing:
///
/// ```py
/// # conftest.py
/// @pytest.fixture
/// def flow() -> bytes: ...
///
/// # test_flow.py
/// @pytest.fixture
/// def helper(flow): ...  # given the class's `flow` only where that is not what asked for it
///
/// class TestFlow:
///     @pytest.fixture
///     def flow(self, helper) -> str: ...
/// ```
///
/// a request that is not read may be given a fixture that finishes, and so may every request where
/// `asking` is not known to be used by a test of `node`. pytest gives a request the next of the
/// fixtures registered under its name, so a function it registers more than once, as a module that
/// imports a fixture of its `conftest.py` has it do, may be set up again while it is being set up.
/// `outer` leaves such functions out (see [`is_registered_once`])
pub(super) fn may_finish_for<'db>(
    db: &'db dyn Db,
    node: &CollectionNode<'db>,
    fixtures: &[Definition<'db>],
    asking: Definition<'db>,
    outer: &[Definition<'db>],
) -> bool {
    let Some((node, direct)) = fixture_nodes(db, asking)
        .iter()
        .find(|(candidate, _)| candidate == node)
    else {
        return true;
    };
    request_graph(db, RequestNode::new(db, node.clone(), direct.clone())).may_finish_while(
        fixtures,
        is_registered_once(db, node, asking)
            .then_some(asking)
            .into_iter()
            .chain(outer.iter().copied()),
    )
}

/// whether pytest registers `fixture` once for the tests of `node`, by one name of one of the
/// node's classes, its module, its conftests and its plugins
pub(super) fn is_registered_once<'db>(
    db: &'db dyn Db,
    node: &CollectionNode<'db>,
    fixture: Definition<'db>,
) -> bool {
    let plugins: FxIndexSet<PluginScope<'db>> = session_plugins(db, node.module)
        .iter()
        .flat_map(SessionPlugins::plugin_groups)
        .flat_map(|group| group.plugins().iter().copied())
        .collect();
    node.fixture_scopes(db)
        .chain(plugins.into_iter().map(|plugin| plugin.search_scope(db)))
        .flat_map(|scope| exposed_fixtures(db, scope))
        .filter(|(_, exposed)| *exposed == fixture)
        .take(2)
        .count()
        == 1
}

/// whether the requests of `fixture` are read for a cycle (see [`recursive_request`]): it is a
/// fixture of a test module or a `conftest.py` of the project
pub(in crate::types) fn requests_may_be_recursive<'db>(
    db: &'db dyn Db,
    fixture: FunctionType<'db>,
) -> bool {
    let file = fixture.definition(db).program_file(db);
    function_framework_role(db, fixture) == Some(FunctionFrameworkRole::PytestFixture)
        && is_test_file(db, file)
        && !is_installed(db, file)
}

/// a node pytest collects tests under, with the names the `parametrize` marks of its tests may pass
/// directly, which shadow every fixture of those names
#[salsa::interned(debug, heap_size = ruff_memory_usage::heap_size)]
struct RequestNode<'db> {
    #[returns(ref)]
    node: CollectionNode<'db>,
    #[returns(ref)]
    direct: DirectNames,
}

/// what a fixture's request of a name may be given for the tests of one node
#[derive(Debug, Clone, Eq, PartialEq, get_size2::GetSize)]
enum Answer {
    /// one of the fixtures at these positions of the graph
    Fixtures(Box<[usize]>),
    /// none: every fixture of the name is being set up already, which pytest refuses
    Recursive,
}

/// a request a fixture makes, with what it may be given, `None` where that is not read
#[derive(Debug, Clone, Eq, PartialEq, get_size2::GetSize)]
struct Request {
    name: Name,
    answer: Option<Answer>,
}

/// every fixture the tests of one node may set up, by every name the node's classes, its module and
/// its conftests expose a fixture under, and every fixture those ask for in turn, each with its
/// requests as pytest answers them for those tests, and whether it never finishes being set up
#[derive(Debug, Default, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
struct RequestGraph<'db> {
    fixtures: Box<[Definition<'db>]>,
    /// each fixture's position in `fixtures`, ordered by the fixture, to find it by
    positions: Box<[(Definition<'db>, usize)]>,
    /// the name pytest certainly finds each fixture under
    names: Box<[Option<Name>]>,
    requests: Box<[Box<[Request]>]>,
    never_finishing: Box<[bool]>,
}

/// the request graph of the tests of `node`, read once for every fixture they may set up
///
/// reading a request may infer a fixture's decorators and parameters, which may ask what the tests
/// of a node use. an empty graph, where no request is a cycle, is the fixpoint's start
fn request_graph<'db>(db: &'db dyn Db, node: RequestNode<'db>) -> &'db RequestGraph<'db> {
    super::project::assert_outside_home("pytest::chains::request_graph");
    request_graph_query(db, node)
}

/// see [`request_graph`]
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _| RequestGraph::default(),
    heap_size = ruff_memory_usage::heap_size,
)]
fn request_graph_query<'db>(db: &'db dyn Db, node: RequestNode<'db>) -> RequestGraph<'db> {
    GraphBuilder::new(db, node.node(db), node.direct(db)).build()
}

impl<'db> RequestGraph<'db> {
    fn position(&self, fixture: Definition<'db>) -> Option<usize> {
        let found = self
            .positions
            .binary_search_by(|(candidate, _)| candidate.cmp(&fixture))
            .ok()?;
        Some(self.positions[found].1)
    }

    /// whether one of `fixtures` may finish being set up while each of `being_set_up` is
    fn may_finish_while(
        &self,
        fixtures: &[Definition<'db>],
        being_set_up: impl IntoIterator<Item = Definition<'db>>,
    ) -> bool {
        let mut waiting = vec![false; self.fixtures.len()];
        for fixture in being_set_up {
            if let Some(position) = self.position(fixture) {
                waiting[position] = true;
            }
        }
        let finishing = finishing_fixtures(&self.requests, &waiting);
        fixtures.iter().any(|fixture| {
            self.position(*fixture)
                .is_none_or(|position| finishing[position])
        })
    }

    /// whether a request is one pytest refuses, or one whose every answer never finishes
    fn refuses(&self, request: &Request) -> bool {
        match &request.answer {
            Some(Answer::Recursive) => true,
            Some(Answer::Fixtures(asked)) => {
                !asked.is_empty() && asked.iter().all(|asked| self.never_finishing[*asked])
            }
            None => false,
        }
    }

    /// the cycle of requests `fixture`'s request of `name` takes part in, as
    /// [`recursive_request`] describes it
    fn cycle(&self, fixture: Definition<'db>, name: &Name) -> Option<Box<[Name]>> {
        let start = self.position(fixture)?;
        if !self.never_finishing[start] {
            return None;
        }
        let own_name = self.names[start].clone()?;
        let request = self.requests[start]
            .iter()
            .find(|request| request.name == *name)?;
        if !self.refuses(request) {
            return None;
        }
        let asked = match request.answer.as_ref()? {
            Answer::Recursive => return Some(Box::new([own_name.clone(), own_name])),
            Answer::Fixtures(asked) => asked,
        };
        // a search from what the request is given back to `fixture`, along requests every answer
        // of which never finishes, each fixture reached with the fixture and the request it is
        // reached through
        let mut reached: Vec<Option<Option<(usize, usize)>>> = vec![None; self.fixtures.len()];
        let mut queue = std::collections::VecDeque::new();
        for asked in asked {
            if reached[*asked].is_none() {
                reached[*asked] = Some(None);
                queue.push_back(*asked);
            }
        }
        while let Some(current) = queue.pop_front() {
            if current == start {
                break;
            }
            for (index, request) in self.requests[current].iter().enumerate() {
                let Some(Answer::Fixtures(next)) = &request.answer else {
                    continue;
                };
                if !self.refuses(request) {
                    continue;
                }
                for next in next {
                    if reached[*next].is_none() {
                        reached[*next] = Some(Some((current, index)));
                        queue.push_back(*next);
                    }
                }
            }
        }
        let mut back = Vec::new();
        let mut current = start;
        while let Some((previous, index)) = reached[current]? {
            back.push(self.requests[previous][index].name.clone());
            current = previous;
        }
        let mut names = vec![own_name, name.clone()];
        names.extend(back.into_iter().rev());
        Some(names.into_boxed_slice())
    }
}

/// what a request is read to be given, as the graph is built
enum ReadAnswer<'db> {
    /// one of these fixtures
    Fixtures(Vec<Definition<'db>>),
    /// none, as every fixture of the name is being set up already
    Recursive,
    /// what is not read
    Unread,
}

impl<'db> ReadAnswer<'db> {
    fn from_levels(levels: Option<Vec<Definition<'db>>>) -> Self {
        levels.map_or(Self::Unread, Self::Fixtures)
    }
}

/// a request a fixture makes, as the graph is built
struct ReadRequest<'db> {
    name: Name,
    answer: ReadAnswer<'db>,
}

/// reads the request graph of one node (see [`request_graph`])
struct GraphBuilder<'a, 'db> {
    db: &'db dyn Db,
    env: ProgramEnvironment<'db>,
    node: &'a CollectionNode<'db>,
    direct: &'a DirectNames,
    modules: Vec<(ProgramFile<'db>, bool)>,
    fixtures: FxIndexMap<Definition<'db>, Vec<ReadRequest<'db>>>,
    /// what a request of each name made by a fixture not of that name is given, read once
    levels: FxHashMap<Name, Option<Vec<Definition<'db>>>>,
    /// how often the node's classes, its module and its conftests hold each fixture under each name
    registrations: FxHashMap<(Name, Definition<'db>), usize>,
}

impl<'a, 'db> GraphBuilder<'a, 'db> {
    fn new(db: &'db dyn Db, node: &'a CollectionNode<'db>, direct: &'a DirectNames) -> Self {
        Self {
            db,
            env: ProgramEnvironment::from_file(node.module),
            node,
            direct,
            modules: std::iter::once((node.module, true))
                .chain(searched_conftests(db, node.module).iter().copied())
                .collect(),
            fixtures: FxIndexMap::default(),
            levels: FxHashMap::default(),
            registrations: FxHashMap::default(),
        }
    }

    fn build(mut self) -> RequestGraph<'db> {
        let db = self.db;
        let mut exposed: FxIndexSet<Name> = FxIndexSet::default();
        for scope in self.node.fixture_scopes(db) {
            for (name, fixture) in exposed_fixtures(db, scope) {
                exposed.insert(name.clone());
                *self
                    .registrations
                    .entry((name.clone(), fixture))
                    .or_default() += 1;
            }
        }
        let mut pending: Vec<Definition<'db>> = Vec::new();
        for name in &exposed {
            if let Some(found) = self.every_level(name) {
                pending.extend(found);
            }
        }
        while let Some(fixture) = pending.pop() {
            if self.fixtures.contains_key(&fixture) {
                continue;
            }
            let requests = self.read_requests(fixture);
            for request in &requests {
                if let ReadAnswer::Fixtures(asked) = &request.answer {
                    pending.extend(asked.iter().copied());
                }
            }
            self.fixtures.insert(fixture, requests);
        }
        self.finish()
    }

    /// the name pytest certainly finds `fixture` under
    fn fixture_name(&self, fixture: Definition<'db>) -> Option<Name> {
        let symbol = fixture.place(self.db).as_symbol()?;
        let binding_name = place_table(self.db, fixture.scope(self.db))
            .symbol(symbol)
            .name();
        fixture_declaration(self.db, fixture)
            .as_ref()?
            .certain_name(binding_name)
            .cloned()
    }

    /// the requests `fixture` makes, each with what it may be given: none for a fixture of an
    /// installed plugin, or one whose parameters are not known
    fn read_requests(&mut self, fixture: Definition<'db>) -> Vec<ReadRequest<'db>> {
        if is_installed(self.db, fixture.program_file(self.db)) {
            return Vec::new();
        }
        let Some(names) = fixture_function(self.db, fixture)
            .and_then(|function| fixture_argument_names(self.db, function))
        else {
            return Vec::new();
        };
        let own_name = self.fixture_name(fixture);
        names
            .iter()
            // pytest makes `request` itself, and sets nothing up for it
            .filter(|name| *name != "request")
            .map(|name| ReadRequest {
                name: name.clone(),
                answer: if own_name.as_ref() == Some(name) && self.may_override(fixture, name) {
                    self.overridden(fixture, name)
                } else {
                    ReadAnswer::from_levels(self.every_level(name))
                },
            })
            .collect()
    }

    /// whether a request `fixture` makes of `name`, the name it declares, is one of the fixture it
    /// overrides. one the node's scopes hold only under other names overrides none, and is given
    /// any fixture of the name, as a fixture of another name is:
    ///
    /// ```py
    /// @pytest.fixture
    /// def client(client): ...
    ///
    /// plain = client
    ///
    /// @pytest.fixture
    /// def client(plain): ...  # `plain` is given the `client` further out than this one
    /// ```
    fn may_override(&self, fixture: Definition<'db>, name: &Name) -> bool {
        self.registrations.contains_key(&(name.clone(), fixture))
            || !self.registrations.keys().any(|(_, held)| *held == fixture)
    }

    /// what `fixture`, which pytest finds under `name`, is given when it asks for `name` itself:
    /// the fixtures one level further out than it, none where there is certainly none, and what is
    /// not read where that is not known, as where a mark may pass the name directly, which pytest
    /// then sets no fixture of up
    fn overridden(&self, fixture: Definition<'db>, name: &Name) -> ReadAnswer<'db> {
        if may_be_supplied_otherwise(
            self.db,
            &self.env,
            self.node.module,
            &self.node.classes,
            &self.modules,
            name,
            &Requester::Fixture(self.direct),
        )
        .is_some()
        {
            return ReadAnswer::Unread;
        }
        match self.further_out(fixture, name) {
            Some(FixtureLookup::Found(found)) => {
                ReadAnswer::Fixtures(found.iter().map(|(fixture, _)| *fixture).collect())
            }
            Some(FixtureLookup::Missing) => ReadAnswer::Recursive,
            Some(FixtureLookup::Request | FixtureLookup::Undetermined(_)) | None => {
                ReadAnswer::Unread
            }
        }
    }

    /// what `fixture` finds one level further out than it under `name`, `None` where that is not
    /// read: a lookup starts from the outermost scope that holds the fixture under the name, and
    /// passes over what is between two that do
    fn further_out(&self, fixture: Definition<'db>, name: &Name) -> Option<FixtureLookup<'db>> {
        if self
            .registrations
            .get(&(name.clone(), fixture))
            .is_some_and(|registrations| *registrations > 1)
        {
            return None;
        }
        overridden_fixture(self.db, self.node, fixture, name)
    }

    /// every fixture of `name` the node's tests find, at every level, which a request of it may be
    /// given as more of them are being set up already, `None` where they are not all read
    fn every_level(&mut self, name: &Name) -> Option<Vec<Definition<'db>>> {
        if let Some(levels) = self.levels.get(name) {
            return levels.clone();
        }
        let levels = self.read_levels(name);
        self.levels.insert(name.clone(), levels.clone());
        levels
    }

    fn read_levels(&self, name: &Name) -> Option<Vec<Definition<'db>>> {
        let FixtureLookup::Found(nearest) = lookup_in_scopes(
            self.db,
            &self.env,
            self.node.module,
            &self.node.classes,
            &self.modules,
            0,
            None,
            name,
            Some(&Requester::Fixture(self.direct)),
        ) else {
            return None;
        };
        let mut levels: Vec<Definition<'db>> = Vec::new();
        let mut level: Vec<Definition<'db>> = nearest.iter().map(|(fixture, _)| *fixture).collect();
        while !level.is_empty() {
            levels.extend(level.iter().copied());
            let mut further: FxIndexSet<Definition<'db>> = FxIndexSet::default();
            for fixture in level {
                match self.further_out(fixture, name)? {
                    FixtureLookup::Found(found) => {
                        further.extend(found.iter().map(|(fixture, _)| *fixture));
                    }
                    FixtureLookup::Missing => {}
                    FixtureLookup::Request | FixtureLookup::Undetermined(_) => return None,
                }
            }
            level = further.into_iter().collect();
        }
        Some(levels)
    }

    /// puts the graph together, and finds the fixtures that never finish being set up: the
    /// largest set of them each of which makes a request pytest refuses, or one whose every answer
    /// is in the set (see [`finishing_fixtures`])
    fn finish(self) -> RequestGraph<'db> {
        let fixtures: Box<[Definition<'db>]> = self.fixtures.keys().copied().collect();
        let names: Box<[Option<Name>]> = fixtures
            .iter()
            .map(|fixture| self.fixture_name(*fixture))
            .collect();
        let requests: Box<[Box<[Request]>]> = self
            .fixtures
            .values()
            .map(|requests| {
                requests
                    .iter()
                    .map(|request| Request {
                        name: request.name.clone(),
                        answer: match &request.answer {
                            ReadAnswer::Recursive => Some(Answer::Recursive),
                            ReadAnswer::Unread => None,
                            ReadAnswer::Fixtures(found) => Some(Answer::Fixtures(
                                found
                                    .iter()
                                    .filter_map(|fixture| self.fixtures.get_index_of(fixture))
                                    .collect(),
                            )),
                        },
                    })
                    .collect()
            })
            .collect();

        let finished = finishing_fixtures(&requests, &vec![false; fixtures.len()]);

        let mut positions: Vec<(Definition<'db>, usize)> = fixtures
            .iter()
            .copied()
            .enumerate()
            .map(|(position, fixture)| (fixture, position))
            .collect();
        positions.sort_unstable();
        RequestGraph {
            fixtures,
            positions: positions.into_boxed_slice(),
            names,
            requests,
            never_finishing: finished.iter().map(|finished| !finished).collect(),
        }
    }
}

/// which fixtures, each with its requests, finish being set up while those `waiting`, which do not,
/// are being set up: a fixture finishes once each of its requests is given a fixture that finishes,
/// or is not read. that is found from the requests that are settled already, each fixture that
/// finishes settling the requests that may be given it, so every request is looked at once for each
/// fixture it may be given
fn finishing_fixtures(requests: &[Box<[Request]>], waiting: &[bool]) -> Vec<bool> {
    // the requests not settled yet of each fixture, and the requests each fixture may be given
    // to, as a fixture and the position of its request
    let mut unsettled: Vec<usize> = vec![0; requests.len()];
    let mut settled: Vec<Vec<bool>> = Vec::with_capacity(requests.len());
    let mut given_to: Vec<Vec<(usize, usize)>> = vec![Vec::new(); requests.len()];
    let mut finished: Vec<bool> = vec![false; requests.len()];
    let mut ready: Vec<usize> = Vec::new();
    for (fixture, fixture_requests) in requests.iter().enumerate() {
        let mut fixture_settled = Vec::with_capacity(fixture_requests.len());
        for (index, request) in fixture_requests.iter().enumerate() {
            let is_settled = match &request.answer {
                None => true,
                Some(Answer::Recursive) => false,
                Some(Answer::Fixtures(asked)) => {
                    for asked in asked {
                        given_to[*asked].push((fixture, index));
                    }
                    asked.is_empty()
                }
            };
            if !is_settled {
                unsettled[fixture] += 1;
            }
            fixture_settled.push(is_settled);
        }
        settled.push(fixture_settled);
        if unsettled[fixture] == 0 && !waiting[fixture] {
            finished[fixture] = true;
            ready.push(fixture);
        }
    }
    while let Some(fixture) = ready.pop() {
        for (asking, index) in &given_to[fixture] {
            if settled[*asking][*index] {
                continue;
            }
            settled[*asking][*index] = true;
            unsettled[*asking] -= 1;
            if unsettled[*asking] == 0 && !finished[*asking] && !waiting[*asking] {
                finished[*asking] = true;
                ready.push(*asking);
            }
        }
    }
    finished
}
