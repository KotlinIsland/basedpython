//! the strings of a module that ask pytest for a fixture by name
//!
//! a test asks for a fixture by naming it as a parameter, and also by naming it in a string: an
//! argument of a `usefixtures` mark, which pytest reads for the tests the mark applies to, or the
//! argument of a `request.getfixturevalue` call, which looks the fixture up for the test or the
//! fixture whose `request` it is
//!
//! ```py
//! @pytest.mark.usefixtures("database")
//! def test_query(request):
//!     request.getfixturevalue("cache")
//! ```
//!
//! each string is resolved as a parameter of the same name would be, for every test the mark
//! applies to or for the function whose `request` the call is made on, wherever in it, a lambda or
//! a nested function included (see [`super::lookup_fixture`])
//!
//! a request the strings leave out, whose name is not written as a string of one part or whose
//! tests or fixture are not known, is listed apart (see [`unread_fixture_requests`])

use ruff_db::parsed::parsed_module;
use ruff_python_ast::name::Name;
use ruff_python_ast::statement_visitor::{StatementVisitor, walk_stmt};
use ruff_python_ast::visitor::source_order::{self, SourceOrderVisitor, TraversalSignal};
use ruff_python_ast::{self as ast, AnyNodeRef};
use ruff_text_size::{Ranged, TextRange};
use rustc_hash::{FxHashMap, FxHashSet};
use ty_module_resolver::{KnownModule, file_to_module};
use ty_python_core::definition::{Definition, DefinitionKind};
use ty_python_core::scope::{NodeWithScopeRef, ScopeId};
use ty_python_core::{Program, ProgramFile, global_scope, semantic_index};

use super::collection::{PytestTestKind, pytest_tests_in_file};
use super::fixtures::FixtureExposure;
use super::nodes::{CollectionNode, collected_test_modules, module_collection, test_nodes};
use super::renaming::{ParameterRequest, parameter_function, parameter_request};
use super::{
    FixtureLookup, NodeLookup, Requester, callable_definition, has_unreadable_parametrize,
    is_mark_decorator, lookup_at_node, lookup_fixture, may_be_mark_decorator,
    may_be_mark_generator, parametrized_names, pytestmark_elements,
};
use crate::place::{Place, known_module_symbol};
use crate::types::definition_resolution::visible_definitions_for_name;
use crate::types::infer::{
    infer_complete_scope_types, infer_definition_types, original_class_type,
};
use crate::types::{ClassBase, ClassType, FunctionType, KnownClass, ProgramEnvironment, Type};
use crate::{Db, FxIndexMap, FxIndexSet};

/// a string of a module that names a fixture pytest looks up for a test, with what it finds
#[derive(Debug, Clone, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub struct LiteralFixtureRequest<'db> {
    /// the string's content, without its quotes
    range: TextRange,
    /// the exposures of every fixture the name resolves to, for any test the string asks for
    exposures: Box<[FixtureExposure<'db>]>,
}

impl<'db> LiteralFixtureRequest<'db> {
    /// the string's content, without its quotes
    pub fn range(&self) -> TextRange {
        self.range
    }

    /// the exposures of every fixture the name resolves to, for any test the string asks for
    pub fn exposures(&self) -> &[FixtureExposure<'db>] {
        &self.exposures
    }
}

/// the strings of `file` that name a fixture pytest looks up, in source order: each argument of a
/// `usefixtures` mark of a test, of a class tests are collected under or of the module's or a
/// class's `pytestmark`, and the argument of each `request.getfixturevalue` call made on the
/// `request` pytest gives a test or a fixture. a string pytest resolves to no fixture the checker reads is left out, and so is
/// one a `parametrize` mark of the test passes directly, which pytest does not look up
///
/// a mark applies to a test under each node it is collected under (see [`super::nodes`]): a mark
/// of a class to the tests it collects, its bases' among them, and the module's `pytestmark` to
/// the tests collected from the module. its string is looked up from each of those nodes
///
/// a mark's argument written in another module, through a mark that module binds to a name, is
/// left out of both, and a string written of several parts, which has no one range, too
#[salsa::tracked(returns(deref), heap_size = ruff_memory_usage::heap_size)]
pub fn literal_fixture_requests<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
) -> Box<[LiteralFixtureRequest<'db>]> {
    let mut requests = Requests::default();
    for (range, string) in fixture_strings(db, file) {
        for requester in &string.requesters {
            if parametrized_names(db, requester.function()).may_pass(&string.name) {
                continue;
            }
            if let FixtureLookup::Found(fixtures) = requester.lookup(db, &string.name) {
                requests.add(
                    range,
                    fixtures.iter().flat_map(|(_, found)| &found.exposures),
                );
            }
        }
    }
    requests.finish()
}

/// a string of a module that names a fixture, with what it asks for it on behalf of
pub(super) struct FixtureString<'db> {
    /// the name the string spells
    pub(super) name: Name,
    /// the names the other strings of the same `usefixtures` mark spell
    pub(super) others: Vec<Name>,
    pub(super) requesters: Vec<StringRequester<'db>>,
}

/// what a string naming a fixture asks for it on behalf of
pub(super) enum StringRequester<'db> {
    /// a test a `usefixtures` mark applies to, collected under the node
    Marked(FunctionType<'db>, CollectionNode<'db>),
    /// the test or the fixture whose `request.getfixturevalue` call it is the argument of
    Called(FunctionType<'db>),
}

impl<'db> StringRequester<'db> {
    pub(super) fn function(&self) -> FunctionType<'db> {
        match self {
            Self::Marked(function, _) | Self::Called(function) => *function,
        }
    }

    /// what pytest finds for `name` asked for so
    pub(super) fn lookup(&self, db: &'db dyn Db, name: &Name) -> FixtureLookup<'db> {
        match self {
            Self::Marked(function, node) => {
                let env = ProgramEnvironment::from_file(function.program_file(db));
                let requester = Requester::Function(*function);
                match lookup_at_node(db, &env, node, *function, name, &requester, false) {
                    NodeLookup::Lookup(lookup) => lookup,
                    // only a fixture asking for its own name is unregistered
                    NodeLookup::Unregistered => FixtureLookup::Missing,
                }
            }
            Self::Called(function) => lookup_fixture(db, *function, name).clone(),
        }
    }

    /// what [`Self::lookup`] depends on besides the name, so that requesters of equal keys find
    /// the same for every name: a mark's request is looked up under the node the test is collected
    /// under, for a test of the module its `def` is in, and is undetermined for a test whose
    /// `parametrize` marks may pass any name (see [`super::lookup_at_node`]). the tests a class's
    /// or a module's mark applies to mostly share one
    pub(super) fn lookup_key(&self, db: &'db dyn Db) -> LookupKey<'db> {
        match self {
            Self::Marked(function, node) => {
                let module = function.program_file(db);
                let env = ProgramEnvironment::from_file(module);
                LookupKey::Node {
                    node: node.clone(),
                    module,
                    unreadable_parametrize: has_unreadable_parametrize(db, &env, *function),
                }
            }
            Self::Called(function) => LookupKey::Function(*function),
        }
    }
}

/// see [`StringRequester::lookup_key`]
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum LookupKey<'db> {
    Node {
        node: CollectionNode<'db>,
        module: ProgramFile<'db>,
        unreadable_parametrize: bool,
    },
    Function(FunctionType<'db>),
}

/// the strings of `file` that name a fixture pytest looks up, by the range of their content, each
/// with every test or fixture it is looked up for (see [`literal_fixture_requests`])
pub(super) fn fixture_strings<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
) -> FxIndexMap<TextRange, FixtureString<'db>> {
    let env = ProgramEnvironment::from_file(file);
    let mut strings: FxIndexMap<TextRange, FixtureString<'db>> = FxIndexMap::default();
    let mut add =
        |range: TextRange, name: Name, others: &[Name], requester: StringRequester<'db>| {
            strings
                .entry(range)
                .or_insert_with(|| FixtureString {
                    name,
                    others: others.to_vec(),
                    requesters: Vec::new(),
                })
                .requesters
                .push(requester);
        };

    // the `usefixtures` marks that apply to a test under a node
    let mut marks = MarkStrings::default();
    for (test, node) in tests_marked_in(db, file) {
        let Some(function) = infer_definition_types(db, test).function_type(test) else {
            continue;
        };
        let mut names: Vec<MarkString> = Vec::new();
        if test.program_file(db) == file {
            names.extend_from_slice(marks.of_function(db, &env, file, test));
        }
        for class in classes_marking(db, &node.classes) {
            if class.program_file(db) == file {
                names.extend_from_slice(marks.of_class(db, &env, file, class));
            }
        }
        if node.module == file {
            names.extend_from_slice(marks.of_module(db, &env, file));
        }
        for string in names {
            add(
                string.range,
                string.name,
                &string.others,
                StringRequester::Marked(function, node.clone()),
            );
        }
    }

    // the `getfixturevalue` calls made on the `request` of a test or a fixture
    let module = parsed_module(db, file.python_file(db)).load(db);
    for request in named_requests(db, &env, file, module.suite()) {
        if let Some(function) = request.requester
            && let Some(ast::Expr::StringLiteral(literal)) = request.argument
            && let Some((range, name)) = single_part(literal)
        {
            add(range, name, &[], StringRequester::Called(function));
        }
    }

    strings
}

/// the tests pytest collects, each under every node it is collected under, of the project's walk
/// (see [`collected_test_modules`])
#[derive(Debug, Default, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
struct MarkedTests<'db> {
    /// the functions the walk collects, by the definitions of their `def`s
    collected: FxHashSet<Definition<'db>>,
    /// for each module, the tests collected under a node whose marks may be written in it: the
    /// module of the test's `def`, the module it is collected from, and the module of each class
    /// whose marks it carries there
    by_module: FxHashMap<ProgramFile<'db>, Box<[(Definition<'db>, CollectionNode<'db>)]>>,
}

#[salsa::tracked(returns(ref), heap_size = ruff_memory_usage::heap_size)]
fn marked_tests<'db>(db: &'db dyn Db, program: Program<'db>) -> MarkedTests<'db> {
    let mut collected: FxHashSet<Definition<'db>> = FxHashSet::default();
    let mut by_module: FxHashMap<
        ProgramFile<'db>,
        FxIndexSet<(Definition<'db>, CollectionNode<'db>)>,
    > = FxHashMap::default();
    for module in collected_test_modules(db, program) {
        for node_tests in &module_collection(db, *module).nodes {
            for test in node_tests.tests() {
                if !collected.insert(test) {
                    continue;
                }
                for (node, _) in test_nodes(db, test) {
                    let modules = std::iter::once(test.program_file(db))
                        .chain(std::iter::once(node.module))
                        .chain(
                            classes_marking(db, &node.classes)
                                .into_iter()
                                .map(|class| class.program_file(db)),
                        );
                    for module in modules {
                        by_module
                            .entry(module)
                            .or_default()
                            .insert((test, node.clone()));
                    }
                }
            }
        }
    }
    collected.shrink_to_fit();
    let mut by_module: FxHashMap<_, Box<[_]>> = by_module
        .into_iter()
        .map(|(module, tests)| (module, tests.into_iter().collect()))
        .collect();
    by_module.shrink_to_fit();
    MarkedTests {
        collected,
        by_module,
    }
}

/// the tests whose marks may be written in `file`, each with a node it is collected under: those
/// of the project's walk, and the tests of `file` itself that the walk does not reach, under the
/// nodes the checker types them for
fn tests_marked_in<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
) -> FxIndexSet<(Definition<'db>, CollectionNode<'db>)> {
    let marked = marked_tests(db, file.program(db));
    let mut tests: FxIndexSet<(Definition<'db>, CollectionNode<'db>)> = marked
        .by_module
        .get(&file)
        .into_iter()
        .flatten()
        .cloned()
        .collect();
    for test in pytest_tests_in_file(db, file) {
        let function = test.function();
        if test.kind() != PytestTestKind::Pytest || marked.collected.contains(&function) {
            continue;
        }
        for (node, _) in test_nodes(db, function) {
            tests.insert((function, node.clone()));
        }
    }
    tests
}

/// the classes whose marks a test collected under `classes` carries: each of them with the bases
/// the checker knows of (`get_unpacked_marks` reads a class's marks through its MRO)
fn classes_marking<'db>(db: &'db dyn Db, classes: &[Definition<'db>]) -> Vec<Definition<'db>> {
    let mut marking = Vec::new();
    for class in classes {
        let Some(class_type) = original_class_type(db, *class) else {
            if !marking.contains(class) {
                marking.push(*class);
            }
            continue;
        };
        for base in class_type.iter_mro(db) {
            if let ClassBase::Class(base) = base
                && !base.is_object(db)
                && let Some((base, _)) = base.static_class_literal(db)
            {
                let definition = base.definition(db);
                if !marking.contains(&definition) {
                    marking.push(definition);
                }
            }
        }
    }
    marking
}

/// a string of a `usefixtures` mark
#[derive(Clone)]
struct MarkString {
    /// the string's content
    range: TextRange,
    /// the name it spells
    name: Name,
    /// the names the mark's other strings spell
    others: Vec<Name>,
}

/// the strings of the `usefixtures` marks written in a module, read once for every test they apply
/// to
#[derive(Default)]
struct MarkStrings<'db> {
    functions: FxHashMap<Definition<'db>, Vec<MarkString>>,
    classes: FxHashMap<Definition<'db>, Vec<MarkString>>,
    module: Option<Vec<MarkString>>,
}

impl<'db> MarkStrings<'db> {
    /// the names of the marks the function `definition` is decorated with
    fn of_function(
        &mut self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        file: ProgramFile<'db>,
        definition: Definition<'db>,
    ) -> &[MarkString] {
        self.functions.entry(definition).or_insert_with(|| {
            let mut names = Vec::new();
            if let DefinitionKind::Function(function) = definition.kind(db) {
                let module = parsed_module(db, file.python_file(db)).load(db);
                for decorator in &function.node(&module).decorator_list {
                    usefixtures_strings(
                        db,
                        env,
                        file,
                        definition,
                        &decorator.expression,
                        &mut names,
                    );
                }
            }
            names
        })
    }

    /// the names of the marks the class `definition` is decorated with and its `pytestmark` holds
    fn of_class(
        &mut self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        file: ProgramFile<'db>,
        definition: Definition<'db>,
    ) -> &[MarkString] {
        self.classes.entry(definition).or_insert_with(|| {
            let mut names = Vec::new();
            if let DefinitionKind::Class(class) = definition.kind(db) {
                let module = parsed_module(db, file.python_file(db)).load(db);
                let class = class.node(&module);
                for decorator in &class.decorator_list {
                    usefixtures_strings(
                        db,
                        env,
                        file,
                        definition,
                        &decorator.expression,
                        &mut names,
                    );
                }
                let body = semantic_index(db, file)
                    .node_scope(NodeWithScopeRef::Class(class))
                    .to_scope_id(db, file);
                pytestmark_elements(db, body, &mut |definition, mark| {
                    usefixtures_strings(db, env, file, definition, mark, &mut names);
                });
            }
            names
        })
    }

    /// the names of the marks the module's `pytestmark` holds
    fn of_module(
        &mut self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        file: ProgramFile<'db>,
    ) -> &[MarkString] {
        self.module.get_or_insert_with(|| {
            let mut names = Vec::new();
            pytestmark_elements(db, global_scope(db, file), &mut |definition, mark| {
                usefixtures_strings(db, env, file, definition, mark, &mut names);
            });
            names
        })
    }
}

/// pushes the strings written in `file` that the `usefixtures` mark `expression`, written in the
/// scope of `definition`, names fixtures with onto `names`
fn usefixtures_strings<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: ProgramFile<'db>,
    definition: Definition<'db>,
    expression: &ast::Expr,
    names: &mut Vec<MarkString>,
) {
    super::marks::read_mark(db, env, definition, expression, &mut |name, arguments| {
        if name != "usefixtures" {
            return;
        }
        // `_getusefixturesnames` takes the mark's positional arguments
        let strings: Vec<(TextRange, Name)> = arguments
            .positional()
            .iter()
            .filter(|(written_in, _)| written_in.program_file(db) == file)
            .filter_map(|(_, argument)| argument.as_string_literal_expr().and_then(single_part))
            .collect();
        for (index, (range, name)) in strings.iter().enumerate() {
            names.push(MarkString {
                range: *range,
                name: name.clone(),
                others: strings
                    .iter()
                    .enumerate()
                    .filter(|(other, _)| *other != index)
                    .map(|(_, (_, name))| name.clone())
                    .collect(),
            });
        }
    });
}

/// the range of the content of `literal`, a string of one part, with the name it spells
pub(super) fn single_part(literal: &ast::ExprStringLiteral) -> Option<(TextRange, Name)> {
    let [part] = literal.value.as_slice() else {
        return None;
    };
    Some((
        ast::StringLikePart::String(part).content_range(),
        Name::new(part.value.as_ref()),
    ))
}

/// the strings found to ask for fixtures, each with the exposures of every fixture it may resolve
/// to
#[derive(Default)]
struct Requests<'db> {
    exposures: FxIndexMap<TextRange, Vec<FixtureExposure<'db>>>,
}

impl<'db> Requests<'db> {
    /// the string at `range` asks for a fixture found through `exposures`, as well as for any it
    /// is found to ask for already
    fn add<'a>(
        &mut self,
        range: TextRange,
        exposures: impl IntoIterator<Item = &'a FixtureExposure<'db>>,
    ) where
        'db: 'a,
    {
        let known = self.exposures.entry(range).or_default();
        for exposure in exposures {
            if !known.contains(exposure) {
                known.push(exposure.clone());
            }
        }
    }

    fn finish(self) -> Box<[LiteralFixtureRequest<'db>]> {
        let mut requests: Vec<_> = self
            .exposures
            .into_iter()
            .filter(|(_, exposures)| !exposures.is_empty())
            .map(|(range, exposures)| LiteralFixtureRequest {
                range,
                exposures: exposures.into_boxed_slice(),
            })
            .collect();
        requests.sort_by_key(|request| request.range.start());
        requests.into_boxed_slice()
    }
}

/// a request a module makes of pytest by a name, in a function of any kind or in none: an argument
/// of a call of `FixtureRequest.getfixturevalue`, or of a call making a `usefixtures` mark or a mark
/// whose name cannot be told, each found by the type of what is called
///
/// ```py
/// def helper(request: pytest.FixtureRequest):
///     return request.getfixturevalue("backend")  # whose `request` it is cannot be told
///
/// def test_query(request):
///     load = lambda: request.getfixturevalue("backend")  # `test_query`'s
///     request.getfixturevalue(NAME)  # whatever `NAME` holds
/// ```
pub(super) struct NamedRequest<'a, 'db> {
    /// the argument, or the call when which argument names the fixture cannot be told
    pub(super) range: TextRange,
    pub(super) argument: Option<&'a ast::Expr>,
    /// the names the argument may hold, `None` when it may hold any
    pub(super) names: Option<Vec<Name>>,
    /// the test or the fixture whose `request` a `getfixturevalue` call is made on, when its
    /// receiver can be nothing else
    pub(super) requester: Option<FunctionType<'db>>,
}

/// the requests by name `suite`, the body of `file`, makes anywhere in it (see [`NamedRequest`])
pub(super) fn named_requests<'a, 'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: ProgramFile<'db>,
    suite: &'a [ast::Stmt],
) -> Vec<NamedRequest<'a, 'db>> {
    let index = semantic_index(db, file);
    let mut calls = CallCollector::default();
    source_order::walk_body(&mut calls, suite);
    let getfixturevalue = getfixturevalue_definition(db, env);
    let usefixtures = usefixtures_mark_class(db, env);
    let mut requests = Vec::new();
    for call in calls.calls {
        let Some(scope) = index.try_expression_scope_id(&ast::ExprRef::Call(call)) else {
            continue;
        };
        let scope = scope.to_scope_id(db, file);
        let inference = infer_complete_scope_types(db, scope);
        let Some(callee) = inference.try_expression_type(&*call.func) else {
            continue;
        };
        let type_of = |expression: &ast::Expr| inference.try_expression_type(expression);

        if let Some(getfixturevalue) = getfixturevalue
            && let Some(bound) = called_getfixturevalue(db, callee, getfixturevalue)
        {
            // `getfixturevalue(self, argname)`, called on a request or with one
            let (argument, receiver) = if bound {
                let receiver = match &*call.func {
                    ast::Expr::Attribute(attribute) => Some(&*attribute.value),
                    _ => None,
                };
                (call.arguments.find_argument_value("argname", 0), receiver)
            } else {
                (
                    call.arguments.find_argument_value("argname", 1),
                    call.arguments.find_argument_value("self", 0),
                )
            };
            requests.push(NamedRequest {
                range: argument.map_or(call.range(), Ranged::range),
                argument,
                names: argument.and_then(|argument| argument_names(db, env, argument, type_of)),
                requester: receiver.and_then(|receiver| request_owner(db, scope, receiver)),
            });
            continue;
        }

        match called_mark(db, env, usefixtures, &call.func, &type_of) {
            CalledMark::Usefixtures | CalledMark::Unknown => {}
            CalledMark::Other | CalledMark::NotAMark => continue,
        }
        // `_getusefixturesnames` takes the mark's positional arguments
        for argument in &call.arguments.args {
            requests.push(NamedRequest {
                range: argument.range(),
                argument: (!argument.is_starred_expr()).then_some(argument),
                names: if argument.is_starred_expr() {
                    None
                } else {
                    argument_names(db, env, argument, type_of)
                },
                requester: None,
            });
        }
    }
    requests
}

/// a request by a name that [`fixture_strings`] does not read: one whose name is not written as a
/// string of one part, or that is not tied to the tests or the fixture it asks on behalf of
#[derive(Debug, Clone, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct UnreadRequest {
    /// the argument, or the call when which argument names the fixture cannot be told
    pub(super) range: TextRange,
    /// the names it may ask for, `None` when it may ask for any
    pub(super) names: Option<Box<[Name]>>,
    /// whether its name is written as a string of one part
    pub(super) written: bool,
}

/// the requests by name `file` makes that [`fixture_strings`] does not read (see
/// [`UnreadRequest`])
#[salsa::tracked(returns(deref), heap_size = ruff_memory_usage::heap_size)]
pub(super) fn unread_fixture_requests<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
) -> Box<[UnreadRequest]> {
    let env = ProgramEnvironment::from_file(file);
    let strings = fixture_strings(db, file);
    let module = parsed_module(db, file.python_file(db)).load(db);
    named_requests(db, &env, file, module.suite())
        .into_iter()
        .filter_map(|request| {
            let written = request
                .argument
                .and_then(ast::Expr::as_string_literal_expr)
                .and_then(single_part);
            if written
                .as_ref()
                .is_some_and(|(range, _)| strings.contains_key(range))
            {
                return None;
            }
            Some(UnreadRequest {
                range: request.range,
                names: request.names.map(Vec::into_boxed_slice),
                written: written.is_some(),
            })
        })
        .collect()
}

/// the names `argument` may hold: what its string spells, or each string its type says it may be,
/// a value that cannot be a string holding none. `None` when it may hold any
fn argument_names<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    argument: &ast::Expr,
    type_of: impl Fn(&ast::Expr) -> Option<Type<'db>>,
) -> Option<Vec<Name>> {
    if let ast::Expr::StringLiteral(literal) = argument {
        return Some(vec![Name::new(literal.value.to_str())]);
    }
    let ty = type_of(argument)?;
    let string = KnownClass::Str.to_instance(db, env);
    let elements = match ty {
        Type::Union(union) => union.elements(db).to_vec(),
        ty => vec![ty],
    };
    let mut names = Vec::new();
    for element in elements {
        if let Some(literal) = element.as_string_literal() {
            names.push(Name::new(literal.value(db)));
        } else if !element.is_disjoint_from(db, env, string) {
            return None;
        }
    }
    Some(names)
}

/// the test or the fixture whose own `request` `receiver`, read in `scope`, is: the parameter
/// pytest gives its `request`, where that parameter is every definition the name may be
fn request_owner<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
    receiver: &ast::Expr,
) -> Option<FunctionType<'db>> {
    let ast::Expr::Name(name) = receiver else {
        return None;
    };
    let definitions = visible_definitions_for_name(db, scope, &name.id);
    let (Some(parameter), 1) = (definitions.first(), definitions.len()) else {
        return None;
    };
    match parameter_request(db, *parameter)? {
        ParameterRequest::Request => parameter_function(db, *parameter),
        ParameterRequest::Fixture(_)
        | ParameterRequest::Fixtures
        | ParameterRequest::Missing
        | ParameterRequest::Undetermined => None,
    }
}

/// the definition of pytest's `FixtureRequest.getfixturevalue`
fn getfixturevalue_definition<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
) -> Option<Definition<'db>> {
    let Place::Defined(request) =
        known_module_symbol(db, env, KnownModule::PytestFixtures, "FixtureRequest").place
    else {
        return None;
    };
    let Place::Defined(member) = request.ty.member(db, env, "getfixturevalue").place else {
        return None;
    };
    callable_definition(db, member.ty)
}

/// whether `callee` may be pytest's `FixtureRequest.getfixturevalue`, `getfixturevalue`: `true`
/// when bound to a request, `false` when the request is passed to it
fn called_getfixturevalue<'db>(
    db: &'db dyn Db,
    callee: Type<'db>,
    getfixturevalue: Definition<'db>,
) -> Option<bool> {
    let elements = match callee {
        Type::Union(union) => union.elements(db).to_vec(),
        Type::Intersection(intersection) => intersection.positive(db).iter().copied().collect(),
        callee => vec![callee],
    };
    elements
        .into_iter()
        .find(|element| callable_definition(db, *element) == Some(getfixturevalue))
        .map(|element| matches!(element, Type::BoundMethod(_)))
}

/// what mark a call of `callee` makes, as far as `usefixtures` goes
enum CalledMark {
    Usefixtures,
    /// a mark of another name
    Other,
    /// a mark whose name cannot be told
    Unknown,
    NotAMark,
}

/// the mark calling `callee` makes: `pytest.mark.usefixtures`, read by the type of `pytest.mark`
/// as [`super::marks`] reads a mark, a call of it or its `with_args`, or a value of the class pytest
/// declares that mark with. `usefixtures` is the class of `pytest.mark.usefixtures` when pytest
/// declares one of its own for it
fn called_mark<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    usefixtures: Option<ClassType<'db>>,
    callee: &ast::Expr,
    type_of: &dyn Fn(&ast::Expr) -> Option<Type<'db>>,
) -> CalledMark {
    let Some(ty) = type_of(callee) else {
        return CalledMark::NotAMark;
    };
    if !may_be_mark_decorator(db, env, ty) {
        return CalledMark::NotAMark;
    }
    match callee {
        ast::Expr::Attribute(attribute)
            if attribute.attr.as_str() == "with_args"
                && type_of(&attribute.value)
                    .is_some_and(|value| may_be_mark_decorator(db, env, value)) =>
        {
            return called_mark(db, env, usefixtures, &attribute.value, type_of);
        }
        ast::Expr::Attribute(attribute)
            if type_of(&attribute.value)
                .is_some_and(|value| may_be_mark_generator(db, env, value)) =>
        {
            return if attribute.attr.as_str() == "usefixtures" {
                CalledMark::Usefixtures
            } else {
                CalledMark::Other
            };
        }
        // calling a mark with what it cannot decorate makes the same mark, with more arguments
        ast::Expr::Call(call) => return called_mark(db, env, usefixtures, &call.func, type_of),
        _ => {}
    }
    let elements = match ty {
        Type::Union(union) => union.elements(db).to_vec(),
        ty => vec![ty],
    };
    let mut called = CalledMark::NotAMark;
    for element in elements {
        if !is_mark_decorator(db, env, element) {
            continue;
        }
        let class = element.nominal_class(db, env);
        if usefixtures.is_some() && class == usefixtures {
            return CalledMark::Usefixtures;
        }
        // a class pytest declares for one of its other marks
        let declared_for_other = class
            .and_then(|class| class.static_class_literal(db))
            .is_some_and(|(class, _)| {
                class.name(db).as_str() != "MarkDecorator"
                    && file_to_module(db, class.program_file(db).resolver_file(db))
                        .and_then(|module| module.known(db))
                        == Some(KnownModule::PytestMarkStructures)
            });
        called = if declared_for_other && !matches!(called, CalledMark::Unknown) {
            CalledMark::Other
        } else {
            CalledMark::Unknown
        };
    }
    called
}

/// the class of the marks `pytest.mark.usefixtures` gives, when pytest declares one for it alone
fn usefixtures_mark_class<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
) -> Option<ClassType<'db>> {
    let Place::Defined(generator) =
        known_module_symbol(db, env, KnownModule::PytestMarkStructures, "MarkGenerator").place
    else {
        return None;
    };
    let generator = generator.ty.to_instance_approximation(db, env)?;
    let Place::Defined(usefixtures) = generator.member(db, env, "usefixtures").place else {
        return None;
    };
    let class = usefixtures.ty.nominal_class(db, env)?;
    let (literal, _) = class.static_class_literal(db)?;
    (literal.name(db).as_str() != "MarkDecorator").then_some(class)
}

/// the functions a module defines, in its body or in a class's, which is where a test or a fixture
/// is defined
#[derive(Default)]
pub(super) struct FunctionCollector<'a> {
    pub(super) functions: Vec<&'a ast::StmtFunctionDef>,
}

impl<'a> StatementVisitor<'a> for FunctionCollector<'a> {
    fn visit_stmt(&mut self, stmt: &'a ast::Stmt) {
        match stmt {
            ast::Stmt::FunctionDef(function) => self.functions.push(function),
            _ => walk_stmt(self, stmt),
        }
    }
}

/// every call a module makes, in any scope
#[derive(Default)]
struct CallCollector<'a> {
    calls: Vec<&'a ast::ExprCall>,
}

impl<'a> SourceOrderVisitor<'a> for CallCollector<'a> {
    fn enter_node(&mut self, node: AnyNodeRef<'a>) -> TraversalSignal {
        if let AnyNodeRef::ExprCall(call) = node {
            self.calls.push(call);
        }
        TraversalSignal::Traverse
    }
}
