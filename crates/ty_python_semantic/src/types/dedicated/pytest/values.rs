//! the values pytest passes a test's parameters from its `parametrize` marks, and a fixture's
//! `request.param`
//!
//! ```py
//! @pytest.mark.parametrize("x, y", [(1, "a"), pytest.param(2.5, None, id="b")])
//! def test_pair(x, y): ...  # `x` is `Literal[1] | float`, `y` is `Literal["a"] | None`
//! ```
//!
//! a test's body is typed with what its marks pass it where it is written, its home: its module
//! and the classes it is defined in, with what may change the marks read off that home alone (see
//! [`home_direct_values`]). the check pass reads every node a run may collect the test under, and
//! checks what each passes against the parameter. either gives a type only where every value is
//! read, as far as what is read below says; anywhere else the parameter is left as it was
//!
//! pytest's own `pytest_generate_tests` hands each `parametrize` mark of a test to
//! `Metafunc.parametrize`, which gives every name the mark passes directly a fixture of its own,
//! found before any other fixture of the name. a name takes the values a mark passes it only where
//! every one of them is read:
//!
//! - for the check pass, the test is read under every node a run may collect it under: those of a
//!   run with no path given, and those of every module of the project a run may name, which pytest
//!   collects whatever its name and wherever it is, that may hold the test: one that imports its
//!   module, maybe through others (see [`super::project_index`]). a name some of those nodes
//!   parametrize and others leave to a fixture is not read
//! - the mark is read off the test, its classes or the module the test is collected from (see
//!   [`Reader::each_mark`]), as one mark: an expression that may hold one of several marks may
//!   pass the name or not
//! - its arguments are written where it is applied, as a mark a variable holds, and the lists in it,
//!   may be changed through the variable (see [`written_at`])
//! - its value sets are a list or tuple display, each set a display or a call of `pytest.param`
//!   that writes out as many values as there are names, and a value of one name is not a
//!   `ParameterSet` held some other way (see [`Reader::may_be_parameter_set`]). or they are the
//!   elements of an iterable that is not a display, each of a type that is no `ParameterSet` and,
//!   for several names, a tuple of as many elements, which give each name its element type (see
//!   [`iterated_values`])
//! - each value is typed as the value of a binding of its own, `x = value` where the mark is
//!   written, rather than by what the mark's call expects of it (see [`binding_value_type`]), and
//!   holds no lambda, whose body is typed only by the statement that holds it (see
//!   [`passed_value`])
//! - nothing may change the marks before pytest applies them, nor what pytest passes the test: no
//!   code of the module or class body that binds the test (see [`marks_may_be_changed`]), no
//!   `pytest_generate_tests` hook that reaches the test's item, function, class or module (see
//!   [`hooks_may_change_marks`]), no hook or plugin that may collect the module in pytest's place,
//!   or sees its collectors, items or reports and may write to what it reaches (see
//!   [`values_may_be_changed`])
//!
//! a mark that is not read, and a `pytest_generate_tests` hook, cannot pass the name values of
//! their own: pytest fails a name parametrized twice, and the test then never runs. what a hook
//! that runs as a test is set up or called, such as `pytest_runtest_setup` or `pytest_pyfunc_call`,
//! does to the arguments of a test it is handed is not read, as it is not for the fixtures a test
//! is passed either
//!
//! `request.param` in a fixture holds what pytest passes the fixture's name indirectly: the values of
//! the `params` of the nearest fixture of its name's chain that declares them, and those of each
//! `parametrize` mark of a test that may use the fixture and passes one of the names the fixture is
//! registered under indirectly. the fixture's body is typed with the `params` of the chain at its
//! home (see [`home_request_params`]). the check pass reads whether pytest passes the fixture a
//! parameter at all where the tests of every module of the project that may pass one of those
//! names, or that imports such a module, are read as above (see [`request_params`]), and checks
//! what each item that sets the fixture up passes it against that type (see
//! [`super::verification::request_param_values`])
//!
//! the marks and values are read without inferring a test's signature or body, but reading the
//! modules that may collect a test infers what they bind, a star import of the fixture's module
//! among them. the queries settle that cycle by fixpoint, starting from values that are not read

use ruff_db::parsed::parsed_module;
use ruff_python_ast::helpers::any_over_expr;
use ruff_python_ast::name::Name;
use ruff_python_ast::{self as ast, AnyRootNodeRef, HasNodeIndex, NodeIndex};
use ruff_text_size::{Ranged, TextRange};
use ty_python_core::ast_node_ref::AstNodeRef;
use ty_python_core::definition::{Definition, DefinitionKind};
use ty_python_core::expression::{Expression, ExpressionKind};
use ty_python_core::{Program, ProgramFile, global_scope, semantic_index};

use super::cases::{
    FixtureDecorator, LongStrings, MarkOrigin, MarkSite, ReadMarks, Reader, displayed_elements,
    fixture_decorator, parametrize_argnames, session_may_change_cases,
};
use super::config::IdOptions;
use super::failures::{
    hooks_may_change_marks, is_generator_test, marks_may_be_changed, written_at,
};
use super::fixtures::fixture_name_candidates;
use super::fixtures::{
    PytestVersion, declared_parameter_names, fixture_declaration, installed_pytest_version,
};
use super::generated::{GENERATE_TESTS_HOOK, class_hook_effects, module_hook_effects};
use super::marks::{MarkArguments, MarkReading};
use super::nodes::{
    CollectionNode, collected_test_modules, collection_may_be_replaced,
    home_collection_may_be_replaced, home_node, module_collection_when_named,
    project_conftests_may_change, test_nodes,
};
use super::plugins::{PluginScope, implements_hook, session_plugins};
use super::project_index::{bound_names, importing_modules, module_index, project_modules};
use super::{
    FixtureLookup, Indirect, Unread, class_decorator_supplies_nothing, decorator_expression_type,
    is_installed, is_test_file, lookup_in_classes_then_modules, overridden_fixture,
    overridden_in_module, searched_conftests,
};
use crate::types::infer::{infer_expression_type_uncached, original_class_type};
use crate::types::{ProgramEnvironment, Type, TypeContext};
use crate::{Db, FxIndexSet};

/// a value pytest passes, at the expression that writes it, or at the iterable pytest takes it
/// from
#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct PassedValue<'db> {
    /// the definition whose scope the expression is written in
    pub(super) definition: Definition<'db>,
    pub(super) range: TextRange,
    /// the expression's node, in the module of `definition`
    node: NodeIndex,
    /// its type as the value of an unannotated binding (see [`binding_value_type`]), or for an
    /// element of an iterable, the type iterating it gives (see [`iterated_values`])
    pub(super) ty: Type<'db>,
    /// whether the expression is an iterable whose elements pytest takes the value from, rather
    /// than the value itself
    iterated: bool,
}

impl<'db> PassedValue<'db> {
    /// the value's type as the value of a binding that declares `declared`, `x: declared = value`.
    /// an element of an iterable has the type iterating it gives whatever is declared
    pub(super) fn declared_as(&self, db: &'db dyn Db, declared: Type<'db>) -> Type<'db> {
        if self.iterated {
            self.ty
        } else {
            binding_value_type(db, self.definition, self.node, Some(declared))
        }
    }
}

/// what one `parametrize` mark passes one of its names
#[derive(Debug, Clone, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
struct MarkName<'db> {
    name: Name,
    /// whether the mark passes the name to the fixture of the name, `None` when that is not known
    indirect: Option<bool>,
    /// what it passes, in the order of its value sets, `None` when that is not read
    values: Option<Box<[PassedValue<'db>]>>,
}

/// what one `parametrize` mark passes, and the expression that holds it
#[derive(Debug, Clone, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct MarkNames<'db> {
    /// the definition whose scope the expression is written in
    pub(super) definition: Definition<'db>,
    pub(super) expression: TextRange,
    names: Box<[MarkName<'db>]>,
}

impl MarkNames<'_> {
    /// the names the mark passes
    pub(super) fn names(&self) -> impl Iterator<Item = &Name> {
        self.names.iter().map(|passed| &passed.name)
    }
}

/// the `parametrize` marks pytest applies to a test collected under one node
#[derive(Debug, Clone, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct NodeMarks<'db> {
    node: CollectionNode<'db>,
    /// what each mark that is read passes, in the order pytest applies them
    pub(super) marks: Box<[MarkNames<'db>]>,
    /// a source of marks that is not read, which may parametrize any name: the first one
    unread: Option<Unread<'db>>,
    /// whether something other than pytest's own collection may change the marks before pytest
    /// applies them, or what pytest passes the test (see [`values_may_be_changed`])
    changed: bool,
}

/// the `parametrize` marks of the test the function `test` defines under each node a run may
/// collect it under: those a run with no path given collects it under (see [`test_nodes`]), and
/// those of every module of the project that may hold the test, which a run may name, as one that
/// imports the test's module, maybe through others (see [`importing_modules`]). none for a
/// generator test, which pytest refuses or leaves out, and where the project's modules are not
/// known, each node's marks are taken to be changed
///
/// reading the nodes infers the bindings of the modules that collect the test, a star import's
/// among them, which may be a fixture whose type is recovered from a body that reads
/// `request.param` (see [`request_params`]). the fixpoint starts from a test with no nodes,
/// whose names are left to its fixtures
pub(super) fn test_marks<'db>(db: &'db dyn Db, test: Definition<'db>) -> &'db [NodeMarks<'db>] {
    super::project::assert_outside_home("pytest::values::test_marks");
    test_marks_query(db, test)
}

/// see [`test_marks`]
#[salsa::tracked(
    returns(deref),
    cycle_initial = |_, _, _, _| Box::default(),
    heap_size = ruff_memory_usage::heap_size,
)]
fn test_marks_query<'db>(db: &'db dyn Db, test: Definition<'db>) -> Box<[NodeMarks<'db>]> {
    if is_generator_test(db, test) {
        return Box::default();
    }
    let program = test.program_file(db).program(db);
    let version = installed_pytest_version(db, program);
    let mut nodes: FxIndexSet<&CollectionNode<'db>> =
        test_nodes(db, test).iter().map(|(node, _)| node).collect();
    let holders = importing_modules(db, program, [test.program_file(db)]);
    // a run with no path given collects the modules it finds, whose nodes are the test's already
    let found = collected_test_modules(db, program);
    for module in holders
        .iter()
        .flatten()
        .filter(|module| !found.contains(module))
    {
        for node_tests in &module_collection_when_named(db, *module).nodes {
            if node_tests.tests().any(|collected| collected == test) {
                nodes.insert(node_tests.node());
            }
        }
    }
    nodes
        .into_iter()
        .map(|node| {
            let mut marks = node_marks(db, test, node, version, ChangeReading::Check);
            marks.changed |= holders.is_none();
            marks
        })
        .collect()
}

/// which hooks and plugins are read for what may change the values pytest passes a test
#[derive(Clone, Copy, PartialEq, Eq)]
enum ChangeReading {
    /// those of the test's home only, as its body is typed (see [`home_values_may_be_changed`])
    Home,
    /// every one the check pass reads (see [`values_may_be_changed`])
    Check,
    /// those of the home, as an item pytest runs is verified: a `pytest_generate_tests` hook that
    /// may change the marks of `metafunc.definition` writes to the item's own state, which is
    /// outside what is verified, so it leaves the marks that are read as they are
    Item,
}

impl ChangeReading {
    fn values_may_be_changed<'db>(self, db: &'db dyn Db, module: ProgramFile<'db>) -> bool {
        match self {
            Self::Home | Self::Item => home_values_may_be_changed(db, module),
            Self::Check => values_may_be_changed(db, module),
        }
    }

    /// whether a hook that may change the marks of the test before pytest applies them is read as
    /// changing them (see [`hooks_may_change_marks`])
    fn reads_mark_hooks(self) -> bool {
        self != Self::Item
    }
}

/// the `parametrize` marks of the test the function `test` defines, collected under `node`, with
/// what may change them read as `reading` says
fn node_marks<'db>(
    db: &'db dyn Db,
    test: Definition<'db>,
    node: &CollectionNode<'db>,
    version: Option<PytestVersion>,
    reading: ChangeReading,
) -> NodeMarks<'db> {
    let options = IdOptions::default();
    let reader = Reader {
        db,
        env: ProgramEnvironment::from_file(node.module),
        file: node.module,
        function: None,
        options: &options,
        long_strings: LongStrings::Kept,
    };
    let mut marks = Vec::new();
    let mut unread: Option<Unread<'db>> = None;
    let file = node.module;
    reader.each_mark(
        test,
        &node.classes,
        &mut |site, arguments| mark_names(&reader, version, site, arguments),
        &mut |read| {
            match read {
                ReadMarks::Unknown(holder) => {
                    unread.get_or_insert(Unread::Marks {
                        holder,
                        file: holder.map_or(file, |holder| holder.program_file(db)),
                        expression: None,
                    });
                }
                ReadMarks::Read {
                    site,
                    reading,
                    marks: count,
                    parametrize,
                } => match reading {
                    MarkReading::Unreadable => {
                        unread.get_or_insert(unread_mark(db, site));
                    }
                    // what `decorators_may_mark` lets through on a function gives it no mark, and
                    // a class decorator that passes the tests nothing gives them none
                    MarkReading::NotAMark => {
                        if site.origin != MarkOrigin::Function
                            && !class_decorator_supplies_nothing_at(db, &reader.env, site)
                        {
                            unread.get_or_insert(unread_mark(db, site));
                        }
                    }
                    MarkReading::Read => {
                        for names in parametrize {
                            let Some(mut names) = names else {
                                unread.get_or_insert(unread_mark(db, site));
                                continue;
                            };
                            // the expression may hold one of several marks, which pass the
                            // names or not
                            if count > 1 {
                                for name in &mut names {
                                    name.indirect = None;
                                    name.values = None;
                                }
                            }
                            marks.push(MarkNames {
                                definition: site.definition,
                                expression: site.expression,
                                names: names.into_boxed_slice(),
                            });
                        }
                    }
                },
            }
            Some(())
        },
    );
    NodeMarks {
        node: node.clone(),
        marks: marks.into_boxed_slice(),
        unread,
        changed: node.open
            || marks_may_be_changed(db, node, test)
            || (reading.reads_mark_hooks()
                && hooks_may_change_marks(db, node.module, &node.classes))
            || reading.values_may_be_changed(db, node.module),
    }
}

/// the mark expression at `site` that is not read, as [`Unread`] names it: of the function or the
/// class it decorates, or of the `pytestmark` of the class body or module it is bound in
fn unread_mark<'db>(db: &'db dyn Db, site: MarkSite<'db>) -> Unread<'db> {
    let holder = match site.origin {
        MarkOrigin::Function | MarkOrigin::Class => Some(site.definition),
        MarkOrigin::Pytestmark => {
            let index = semantic_index(db, site.definition.program_file(db));
            index
                .scope(site.definition.file_scope(db))
                .node()
                .as_class()
                .map(|class| index.expect_single_definition(db, class))
        }
    };
    Unread::Marks {
        holder,
        file: site.definition.program_file(db),
        expression: Some(site.expression),
    }
}

/// whether the expression at `site` is a decorator of a class that passes the tests of the class
/// nothing (see [`class_decorator_supplies_nothing`])
fn class_decorator_supplies_nothing_at<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    site: MarkSite<'db>,
) -> bool {
    let DefinitionKind::Class(class_ref) = site.definition.kind(db) else {
        return false;
    };
    if site.origin != MarkOrigin::Class {
        return false;
    }
    let parsed = parsed_module(db, site.definition.python_file(db)).load(db);
    class_ref
        .node(&parsed)
        .decorator_list
        .iter()
        .find(|decorator| decorator.expression.range() == site.expression)
        .is_some_and(|decorator| {
            class_decorator_supplies_nothing(db, env, site.definition, decorator)
        })
}

/// whether something other than pytest's own collection may change what pytest passes the tests
/// it collects from `module`: a hook or plugin that may collect the module in its place, or that
/// sees its collectors, items or reports and may write to what it reaches, which holds the marks
/// of the tests, the lists their values are written in and the parameters pytest passes (see
/// [`collection_may_be_replaced`] and [`project_conftests_may_change`])
///
/// a `pytest_fixture_setup` hook does not change them: pytest passes the test the value its own
/// implementation of the hook caches on the fixture's definition, not the hook's result, so
/// another implementation changes the value only by writing that state, which is outside what the
/// checker reads
fn values_may_be_changed<'db>(db: &'db dyn Db, module: ProgramFile<'db>) -> bool {
    collection_may_be_replaced(db, module) || project_conftests_may_change(db, module.program(db))
}

/// [`values_may_be_changed`], as the body of a test or a fixture of `module` is typed: only the
/// hooks of the module, the conftests above it and the session's plugins that may make its items
/// (see [`home_collection_may_be_replaced`]). a hook that sees the session's tests to skip,
/// deselect or reorder them leaves every item that runs as pytest made it, and one that writes to
/// an item's own state is outside what the checker reads
fn home_values_may_be_changed<'db>(db: &'db dyn Db, module: ProgramFile<'db>) -> bool {
    home_collection_may_be_replaced(db, module)
}

/// what the `parametrize` mark given `arguments`, held at `site`, passes each of its names, `None`
/// when its names are not read
fn mark_names<'db>(
    reader: &Reader<'_, 'db>,
    version: Option<PytestVersion>,
    site: MarkSite<'db>,
    arguments: &MarkArguments<'_, 'db>,
) -> Option<Vec<MarkName<'db>>> {
    let db = reader.db;
    // a third argument by position is `indirect` before pytest 9.2, and refused from then on
    if arguments.is_unreadable() || arguments.positional().len() > 2 {
        return None;
    }
    let (_, argnames) = arguments.value("argnames", 0)?;
    let (names, whole_sets) = parametrize_argnames(argnames)?;
    // one name written with a comma after it has each set taken as a sequence from pytest 9.1, and
    // whole before
    let whole_sets = if names.len() == 1 && !whole_sets && argnames.is_string_literal_expr() {
        version.map(|version| !version.is_at_least(9, 1))
    } else {
        Some(whole_sets)
    };
    let indirect = match arguments.keyword("indirect") {
        None => Indirect::None,
        Some((definition, indirect)) => Indirect::of_value(db, indirect, &|expression| {
            reader
                .evaluates(definition, expression, 0)
                .then(|| decorator_expression_type(db, definition, expression))
        }),
    };
    // pytest refuses a mark naming `request`, its own fixture, and runs none of the test's cases
    let refused = names.iter().any(|name| name == "request");
    let values = whole_sets
        .filter(|_| !refused && written_at(db, site, arguments))
        .and_then(|whole_sets| mark_values(reader, arguments, names.len(), whole_sets));
    Some(
        names
            .iter()
            .enumerate()
            .map(|(index, name)| MarkName {
                name: name.clone(),
                indirect: match &indirect {
                    Indirect::None => Some(false),
                    Indirect::All => Some(true),
                    Indirect::Names(indirect) => Some(indirect.contains(name)),
                    Indirect::Unknown => None,
                },
                values: values
                    .as_ref()
                    .and_then(|values| values.get(index)?.clone())
                    .map(Vec::into_boxed_slice),
            })
            .collect(),
    )
}

/// the values the `parametrize` mark given `arguments` passes each of its `names` names, in the
/// order of its value sets, each set the value of the one name where `whole_sets` says, `None`
/// when the sets are not read, and `None` for a name whose values are not all read. a mark given
/// no value sets passes nothing, and pytest skips its test
fn mark_values<'db>(
    reader: &Reader<'_, 'db>,
    arguments: &MarkArguments<'_, 'db>,
    names: usize,
    whole_sets: bool,
) -> Option<Vec<Option<Vec<PassedValue<'db>>>>> {
    let (definition, argvalues) = arguments.value("argvalues", 1)?;
    let Some(sets) = displayed_elements(argvalues) else {
        return iterated_values(reader, definition, argvalues, names, whole_sets);
    };
    if sets.is_empty() {
        return None;
    }
    let mut values = vec![Some(Vec::with_capacity(sets.len())); names];
    for set in sets {
        for (index, value) in reader
            .set_values(definition, set, names, whole_sets)?
            .into_iter()
            .enumerate()
        {
            let passed = passed_value(reader, definition, set, value, whole_sets);
            values[index] = values[index]
                .take()
                .zip(passed)
                .map(|(mut values, passed)| {
                    values.push(passed);
                    values
                });
        }
    }
    Some(values)
}

/// the values the `parametrize` mark whose `argvalues` is `iterable`, an expression written in the
/// scope of `definition` that is not a display, passes each of its `names` names: pytest iterates it
/// and takes each element as a value set, so each name is passed what the element type of the
/// iterable gives it. each set is the value of the one name where `whole_sets` says; otherwise
/// pytest unpacks it into the names, which only a tuple of as many elements gives precisely
///
/// ```py
/// @pytest.mark.parametrize("color", Color)              # `color` is `Color`
/// @pytest.mark.parametrize("x, y", pairs())             # `pairs() -> list[tuple[int, str]]`
/// ```
///
/// `None` where the element may be a `ParameterSet`, which pytest takes apart instead, as
/// `[pytest.param(c) for c in Color]` makes, where the iterable cannot be iterated, where an
/// element cannot be unpacked into the names precisely, and where the expression holds a lambda
/// (see [`passed_value`])
fn iterated_values<'db>(
    reader: &Reader<'_, 'db>,
    definition: Definition<'db>,
    iterable: &ast::Expr,
    names: usize,
    whole_sets: bool,
) -> Option<Vec<Option<Vec<PassedValue<'db>>>>> {
    if any_over_expr(iterable, ast::Expr::is_lambda_expr) {
        return None;
    }
    let db = reader.db;
    let node = iterable.node_index().load();
    let element = binding_value_type(db, definition, node, None)
        .try_iterate(db, &reader.env)
        .ok()?
        .homogeneous_element_type(db, &reader.env);
    if reader.type_may_be_parameter_set(element) {
        return None;
    }
    let values: Vec<Type<'db>> = if whole_sets {
        vec![element]
    } else {
        element
            .try_iterate(db, &reader.env)
            .ok()?
            .as_fixed_length()?
            .all_elements()
            .to_vec()
    };
    if values.len() != names {
        return None;
    }
    Some(
        values
            .into_iter()
            .map(|ty| {
                Some(vec![PassedValue {
                    definition,
                    range: iterable.range(),
                    node,
                    ty,
                    iterated: true,
                }])
            })
            .collect(),
    )
}

/// the value `value` of the parameter set `set`, both written in the scope of `definition`, each
/// set being the value of one name where `whole_sets` says, or `None` where its type is not read
/// or a whole set may be a `ParameterSet`, which pytest takes apart
///
/// a value holding a lambda, anywhere in it, is not read. the checker types a lambda's body once,
/// with the parameter types the statement that holds the lambda gives it, here the mark's call
/// (see `annotated_lambda_parameter_type`), so the body of `lambda v: v` written in a mark is not
/// typed as it would be in `x = lambda v: v`, and it is typed by the inference of the test, which
/// reads these values in turn
fn passed_value<'db>(
    reader: &Reader<'_, 'db>,
    definition: Definition<'db>,
    set: &ast::Expr,
    value: &ast::Expr,
    whole_sets: bool,
) -> Option<PassedValue<'db>> {
    if any_over_expr(value, ast::Expr::is_lambda_expr) {
        return None;
    }
    let node = value.node_index().load();
    let ty = binding_value_type(reader.db, definition, node, None);
    let is_param =
        matches!(set, ast::Expr::Call(call) if reader.is_pytest_param(definition, &call.func));
    if whole_sets && !is_param && reader.may_be_parameter_set(definition, value, ty) {
        return None;
    }
    Some(PassedValue {
        definition,
        range: value.range(),
        node,
        ty,
        iterated: false,
    })
}

/// the type of the expression `value`, an expression of the module of `definition` written in its
/// scope, as the value of a binding of its own there, `x = value`, or `x: declared = value` where
/// `declared` is given: the checker's inference of it as a standalone expression, with what the
/// binding declares as its context, which is the type of what pytest passes
///
/// the mark's call types its arguments by what its parameters expect of them, which gives a list,
/// set or dict display, a comprehension or a call a type that depends on the call, so that type is
/// not the one read. a lambda's body is typed by the statement that holds it whatever its context,
/// so a value holding one is not read at all (see [`passed_value`])
///
/// an empty display, `[]` or `set()`, is a `list[Never]` or `set[Never]` under `sound-types`, as
/// what a fixture returning `[]` gives is, so a test passed `[[]]` can't `append` to its parameter.
/// a binding `x = []` is widened by its later uses instead; a parametrized parameter could be
/// widened the same way, from its uses in the test's body, but nothing does that
#[salsa::tracked(
    returns(copy),
    cycle_initial = |_, id, _, _, _, _| Type::divergent(id),
    cycle_fn = |db: &'db dyn Db, cycle, previous: &Type<'db>, result: Type<'db>, definition: Definition<'db>, _, _| {
        let env = ProgramEnvironment::from_file(definition.program_file(db));
        result.cycle_normalized(db, &env, *previous, cycle)
    },
    heap_size = ruff_memory_usage::heap_size,
)]
pub(super) fn binding_value_type<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    value: NodeIndex,
    declared: Option<Type<'db>>,
) -> Type<'db> {
    let _home = super::project::HomeComputation::enter("pytest::values::binding_value_type");
    let module = parsed_module(db, definition.python_file(db)).load(db);
    let AnyRootNodeRef::Expr(node) = module.get_by_index(value) else {
        return Type::unknown();
    };
    // the semantic index makes no standalone expression of a value, which is part of the mark's
    // call, so one is made here, once for each declared type this query is cached for, and only
    // the type is kept
    let expression = Expression::new(
        db,
        definition.scope(db),
        AstNodeRef::new(&module, node),
        None,
        ExpressionKind::Normal,
    );
    infer_expression_type_uncached(
        db,
        expression,
        declared.map_or_else(TypeContext::default, TypeContext::from),
    )
}

/// what `parametrize` marks pass a parameter directly
#[derive(Debug, Clone, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(super) enum DirectValues<'db> {
    /// these values, each of which is read
    Read(Box<[PassedValue<'db>]>),
    /// values that are not all read
    Unread,
}

/// what the `parametrize` marks of the test the function `test` defines pass its parameter `name`
/// directly, `None` where no mark that is read passes it so under any node, which leaves it to a
/// fixture (see the module docs)
pub(super) fn direct_values<'db>(
    db: &'db dyn Db,
    test: Definition<'db>,
    name: &Name,
) -> Option<&'db DirectValues<'db>> {
    test_direct_values(db, test)
        .iter()
        .find(|(passed, _)| passed == name)
        .map(|(_, values)| values)
}

/// the names the `parametrize` marks of the test the function `test` defines may pass it directly
/// under some node, in the order the marks give them
pub(super) fn direct_names<'db>(
    db: &'db dyn Db,
    test: Definition<'db>,
) -> impl Iterator<Item = &'db Name> {
    test_direct_values(db, test).iter().map(|(name, _)| name)
}

/// each name the `parametrize` marks of the test the function `test` defines may pass it directly
/// under some node, with what they pass it (see [`direct_values`])
fn test_direct_values<'db>(
    db: &'db dyn Db,
    test: Definition<'db>,
) -> &'db [(Name, DirectValues<'db>)] {
    super::project::assert_outside_home("pytest::values::test_direct_values");
    test_direct_values_query(db, test)
}

/// see [`test_direct_values`]
#[salsa::tracked(
    returns(deref),
    cycle_initial = |_, _, _, _| Box::default(),
    heap_size = ruff_memory_usage::heap_size,
)]
fn test_direct_values_query<'db>(
    db: &'db dyn Db,
    test: Definition<'db>,
) -> Box<[(Name, DirectValues<'db>)]> {
    direct_values_under(test_marks(db, test))
}

/// what the `parametrize` marks of the test the function `test` defines pass its parameter `name`
/// directly where the test is written, as its body is typed: under its home node, its module and
/// the classes it is defined in, with what may change them read off that home alone (see
/// [`ChangeReading::Home`]). `None` where no mark that is read passes it so, which leaves it to a
/// fixture
pub(super) fn home_direct_values<'db>(
    db: &'db dyn Db,
    test: Definition<'db>,
    name: &Name,
) -> Option<&'db DirectValues<'db>> {
    home_test_direct_values(db, test)
        .iter()
        .find(|(passed, _)| passed == name)
        .map(|(_, values)| values)
}

/// see [`home_direct_values`]
#[salsa::tracked(
    returns(deref),
    cycle_initial = |_, _, _, _| Box::default(),
    heap_size = ruff_memory_usage::heap_size,
)]
fn home_test_direct_values<'db>(
    db: &'db dyn Db,
    test: Definition<'db>,
) -> Box<[(Name, DirectValues<'db>)]> {
    let _home = super::project::HomeComputation::enter("pytest::values::home_test_direct_values");
    if is_generator_test(db, test) {
        return Box::default();
    }
    let version = installed_pytest_version(db, test.program_file(db).program(db));
    let marks = node_marks(db, test, &home_node(db, test), version, ChangeReading::Home);
    direct_values_under(std::slice::from_ref(&marks))
}

/// what the `parametrize` marks of the test the function `test` defines pass it directly when
/// pytest collects it under `node`: each name a mark may pass directly, with what it passes, and
/// the first source of marks that is not read, which may pass any name. what may change them is
/// read off the node's module as an item's is (see [`ChangeReading::Item`]): a hook that sees the
/// session's items to skip, deselect or reorder them leaves every item that runs as pytest made
/// it, and one that writes to an item's or a mark's own state is outside what is verified
pub(super) struct ItemDirectValues<'db> {
    pub(super) names: Box<[(Name, DirectValues<'db>)]>,
    /// each name a mark passes to the fixture of the name, as its `request.param`, with what it
    /// passes it
    pub(super) indirect: Box<[(Name, DirectValues<'db>)]>,
    pub(super) unread: Option<Unread<'db>>,
}

/// see [`ItemDirectValues`]. none for a generator test, which pytest refuses or leaves out
pub(super) fn item_direct_values<'db>(
    db: &'db dyn Db,
    test: Definition<'db>,
    node: &CollectionNode<'db>,
) -> ItemDirectValues<'db> {
    if is_generator_test(db, test) {
        return ItemDirectValues {
            names: Box::default(),
            indirect: Box::default(),
            unread: None,
        };
    }
    let version = installed_pytest_version(db, test.program_file(db).program(db));
    let marks = node_marks(db, test, node, version, ChangeReading::Item);
    ItemDirectValues {
        names: direct_values_under(std::slice::from_ref(&marks)),
        indirect: indirect_values_under(&marks),
        unread: marks.unread,
    }
}

/// each name the `parametrize` marks read under one node pass indirectly, to the fixture of the
/// name as its `request.param`, with what they pass it: values a mark that may be changed passes,
/// or that are not read, are [`DirectValues::Unread`]. a name passed by two marks fails the
/// test's collection, and pytest runs none of its cases
fn indirect_values_under<'db>(node: &NodeMarks<'db>) -> Box<[(Name, DirectValues<'db>)]> {
    let mut names: FxIndexSet<&Name> = FxIndexSet::default();
    for passed in node.marks.iter().flat_map(|mark| &mark.names) {
        if passed.indirect == Some(true) {
            names.insert(&passed.name);
        }
    }
    names
        .into_iter()
        .map(|name| {
            let mut passing = node
                .marks
                .iter()
                .flat_map(|mark| &mark.names)
                .filter(|passed| passed.name == *name);
            let values = match (passing.next(), passing.next()) {
                (Some(passed), None) if !node.changed => match &passed.values {
                    Some(values) => DirectValues::Read(values.clone()),
                    None => DirectValues::Unread,
                },
                _ => DirectValues::Unread,
            };
            (name.clone(), values)
        })
        .collect()
}

/// each name the `parametrize` marks read under `nodes` may pass the test directly, with what they
/// pass it under every one of them (see [`direct_values`])
fn direct_values_under<'db>(nodes: &[NodeMarks<'db>]) -> Box<[(Name, DirectValues<'db>)]> {
    let mut names: FxIndexSet<&Name> = FxIndexSet::default();
    for passed in nodes
        .iter()
        .flat_map(|node| node.marks.iter().flat_map(|mark| &mark.names))
    {
        // a mark whose `indirect` is not known may pass the name directly
        if passed.indirect != Some(true) {
            names.insert(&passed.name);
        }
    }
    names
        .into_iter()
        .map(|name| {
            let mut known = true;
            let mut values: FxIndexSet<PassedValue<'db>> = FxIndexSet::default();
            for node in nodes {
                let mut passing = node
                    .marks
                    .iter()
                    .flat_map(|mark| &mark.names)
                    .filter(|passed| passed.name == *name);
                match (passing.next(), passing.next()) {
                    (Some(passed), None) => match (&passed.values, passed.indirect, node.changed) {
                        (Some(passed), Some(false), false) => {
                            values.extend(passed.iter().copied());
                        }
                        _ => known = false,
                    },
                    // a node where no mark passes the name leaves it to a fixture, and pytest
                    // fails a name parametrized twice
                    _ => known = false,
                }
            }
            let values = if known {
                DirectValues::Read(values.into_iter().collect())
            } else {
                DirectValues::Unread
            };
            (name.clone(), values)
        })
        .collect()
}

/// whether pytest passes the fixture `fixture` declares a parameter, as the check pass reads it from
/// every test of the project that may use it: whether it declares `params`, and whether a
/// `parametrize` mark of a test passes it one indirectly, which also has pytest set it up with the
/// mark's scope. `None` where that is not all read (see the module docs). the fixture's body is
/// typed with what reaches it at its home (see [`home_request_params`])
///
/// pytest registers a fixture under the name of each binding that holds it, so the names it may be
/// passed under are its own and those the modules that import its module bind it to. the modules
/// read are those of the project that may pass one of those names indirectly, or may declare or bind
/// a fixture of one of them that may hand it its parameter, and those that import them (see
/// [`super::project_index`]). every `return None` below is a source of the parameter that is not
/// read
///
/// the modules read here may hold the fixture through a star import, which infers it, and the
/// fixpoint starts from a parameter that is not read
pub(super) fn request_params<'db>(
    db: &'db dyn Db,
    fixture: Definition<'db>,
) -> Option<&'db RequestParams> {
    super::project::assert_outside_home("pytest::values::request_params");
    request_params_query(db, fixture)
}

/// see [`request_params`]
#[salsa::tracked(
    returns(as_ref),
    cycle_initial = |_, _, _, _| None,
    heap_size = ruff_memory_usage::heap_size,
)]
fn request_params_query<'db>(db: &'db dyn Db, fixture: Definition<'db>) -> Option<RequestParams> {
    let file = fixture.program_file(db);
    let program = file.program(db);
    // a plugin's fixture serves the tests of any project that installs it
    if !is_test_file(db, file) || is_installed(db, file) {
        return None;
    }
    let declaration = fixture_declaration(db, fixture).as_ref()?;
    let DefinitionKind::Function(function) = fixture.kind(db) else {
        return None;
    };
    let module = parsed_module(db, fixture.python_file(db)).load(db);
    let binding_name = &function.node(&module).name.id;
    let own_name = declaration.certain_name(binding_name)?;
    let names = fixture_names(db, program, fixture, binding_name, own_name)?;
    let params = fixture_params(db, fixture)?;
    let declared = matches!(params, DeclaredParams::Values(_));
    let mut indirect = false;
    match params {
        DeclaredParams::Values(_) => {}
        // a fixture asking for the one it overrides is handed what that one's `params` pass
        DeclaredParams::None
            if declared_parameter_names(db, fixture)?
                .iter()
                .any(|name| names.contains(name)) =>
        {
            return None;
        }
        DeclaredParams::None => {}
    }
    // a hook of the session may rewrite the parameters of any test it sees
    if values_may_be_changed(db, file) {
        return None;
    }
    // a nearer fixture of the name that may ask for the one it overrides, by a parameter or through
    // the `request` it asks for, whose `getfixturevalue` may look any name up, hands it its
    // parameter
    let asks_for_name = |other: Definition<'db>, name: &Name| {
        declared_parameter_names(db, other).is_none_or(|asked| {
            asked
                .iter()
                .any(|asked| asked == name || asked == "request")
        })
    };
    let selected: Vec<ProgramFile<'db>> = project_modules(db, program)?
        .filter(|module| {
            let index = module_index(db, *module);
            index.indirect.may_contain(&names) || index.handing.may_contain(&names)
        })
        .collect();
    for module in importing_modules(db, program, selected)? {
        let nodes = &module_collection_when_named(db, module).nodes;
        if nodes.is_empty() {
            let index = module_index(db, module);
            // a hook, or a helper, of a module that collects no test may pass the name indirectly
            if index.indirect.may_contain(&names) {
                return None;
            }
            // a `conftest.py` fixture of the name overrides the one further out, which tests of
            // any module below the conftest's directory ask for through it
            if index.handing.may_contain(&names)
                && conftest_may_hand_on(db, module, fixture, &names, &asks_for_name)
            {
                return None;
            }
            continue;
        }
        for node_tests in nodes {
            let node = node_tests.node();
            // a class the checker cannot see may hold tests of its own
            if node.open {
                return None;
            }
            // the names the fixture may be found under for the tests of the node
            let mut found_as: Vec<&Name> = Vec::new();
            for name in &names {
                match lookup_in_classes_then_modules(db, node.module, &node.classes, name) {
                    FixtureLookup::Found(found)
                        if !found.iter().any(|(other, _)| *other == fixture) =>
                    {
                        let nearer: Vec<Definition<'db>> =
                            found.iter().map(|(other, _)| *other).collect();
                        if may_hand_on(db, node, &nearer, fixture, name, &asks_for_name) {
                            return None;
                        }
                    }
                    FixtureLookup::Missing => {}
                    FixtureLookup::Found(_)
                    | FixtureLookup::Request
                    | FixtureLookup::Undetermined(_) => {
                        found_as.push(name);
                    }
                }
            }
            if found_as.is_empty() {
                continue;
            }
            if hooks_may_parametrize(db, node.module, &node.classes) {
                return None;
            }
            // a test that does not use the fixture fails a mark passing its name, and is never run
            for test in node_tests.tests() {
                // the node is one of the test's own, unless the fixpoint has not reached it
                let marks = test_marks(db, test)
                    .iter()
                    .find(|marks| marks.node == *node)?;
                if marks.unread.is_some() || marks.changed {
                    return None;
                }
                for passed in marks.marks.iter().flat_map(|mark| &mark.names) {
                    // a mark whose `indirect` or values are not read may pass the name anything
                    if found_as.contains(&&passed.name) && passed.indirect? {
                        indirect = true;
                        passed.values.as_ref()?;
                    }
                }
            }
        }
    }
    Some(RequestParams { declared, indirect })
}

/// what pytest may pass the fixture `fixture` declares as `request.param`, as its body is typed:
/// the `params` of the first fixture along its name's chain at its home that declares any, where
/// every value of them is read. the chain starts at the fixture and steps to the fixture it
/// overrides while each asks for its own name, as pytest's own `pytest_generate_tests` reads it,
/// which gives the name the parametrization of the nearest fixture of the chain that declares
/// `params`
///
/// ```py
/// # conftest.py
/// @pytest.fixture(params=["eu", "us"])
/// def region(request): ...
///
/// # test_regions.py
/// @pytest.fixture
/// def region(region, request):
///     request.param  # `Literal["eu", "us"]`: the conftest's `params` reach the override
/// ```
///
/// what reaches the fixture from anywhere else is not read here, and is checked where it reaches
/// it: an override nearer a test declaring `params` of its own, and a `parametrize` mark passing
/// the name indirectly. so `None` where no fixture of the chain declares `params`, where the chain
/// is not read, where a hook of the home may parametrize the name or set the fixture up in pytest's
/// place, and for a fixture of a module that is no scope of pytest's, beyond its own `params`
#[salsa::tracked(
    returns(as_deref),
    cycle_initial = |_, _, _, _| None,
    heap_size = ruff_memory_usage::heap_size,
)]
pub(super) fn home_request_params<'db>(
    db: &'db dyn Db,
    fixture: Definition<'db>,
) -> Option<Box<[PassedValue<'db>]>> {
    let _home = super::project::HomeComputation::enter("pytest::values::home_request_params");
    let file = fixture.program_file(db);
    if is_installed(db, file) {
        return None;
    }
    let declaration = fixture_declaration(db, fixture).as_ref()?;
    let DefinitionKind::Function(function) = fixture.kind(db) else {
        return None;
    };
    let module = parsed_module(db, fixture.python_file(db)).load(db);
    let name = declaration
        .certain_name(&function.node(&module).name.id)?
        .clone();
    if home_values_may_be_changed(db, file) {
        return None;
    }
    let node = home_node(db, fixture);
    if hooks_may_parametrize_at_home(db, node.module, &node.classes) {
        return None;
    }
    let mut chain = vec![fixture];
    loop {
        let current = *chain.last()?;
        if let DeclaredParams::Values(values) = fixture_params(db, current)? {
            return Some(values.into_boxed_slice());
        }
        // pytest stops at a fixture that does not ask for the one it overrides
        if !declared_parameter_names(db, current)?.contains(&name) || !is_test_file(db, file) {
            return None;
        }
        let Some(FixtureLookup::Found(found)) = overridden_fixture(db, &node, current, &name)
        else {
            return None;
        };
        let [(overridden, _)] = &*found else {
            return None;
        };
        if chain.contains(overridden) {
            return None;
        }
        chain.push(*overridden);
    }
}

/// what pytest passes a fixture as `request.param` (see [`request_params`])
#[derive(Debug, Clone, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct RequestParams {
    /// whether the fixture declares `params`
    declared: bool,
    /// whether a `parametrize` mark of a test passes it a parameter indirectly
    indirect: bool,
}

impl RequestParams {
    /// whether pytest never passes the fixture a parameter: it declares no `params`, and no
    /// `parametrize` mark passes it one indirectly
    pub(super) fn is_never_passed(&self) -> bool {
        !self.declared && !self.indirect
    }

    /// whether a `parametrize` mark of a test passes the fixture a parameter indirectly
    pub(super) fn is_passed_indirectly(&self) -> bool {
        self.indirect
    }
}

/// the names pytest may find the fixture `fixture` declares under: the name its declaration gives
/// it, or, where it gives none, the names its module and the modules of the project bind what the
/// name of its `def` holds to (see [`bound_names`]). `None` where the project's modules are not
/// known
fn fixture_names<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
    fixture: Definition<'db>,
    binding_name: &Name,
    own_name: &Name,
) -> Option<Vec<Name>> {
    if own_name != binding_name {
        return Some(vec![own_name.clone()]);
    }
    bound_names(db, program, fixture.program_file(db), binding_name)
}

/// whether a fixture the `conftest.py` `conftest` declares under one of `names` may hand
/// `fixture` its parameter: it may ask for the one it overrides, as `asks_for_name` says, and the
/// lookup that asking makes may find `fixture`
fn conftest_may_hand_on<'db>(
    db: &'db dyn Db,
    conftest: ProgramFile<'db>,
    fixture: Definition<'db>,
    names: &[Name],
    asks_for_name: &dyn Fn(Definition<'db>, &Name) -> bool,
) -> bool {
    let scope = global_scope(db, conftest);
    names.iter().any(|name| {
        fixture_name_candidates(db, scope)
            .iter()
            .flat_map(|candidate| &*candidate.exposures)
            .filter(|exposure| exposure.name() == name && exposure.fixture() != fixture)
            .any(|exposure| {
                asks_for_name(exposure.fixture(), name)
                    && match overridden_in_module(db, conftest, exposure.fixture(), name) {
                        None | Some(FixtureLookup::Missing) => false,
                        Some(FixtureLookup::Found(found)) => {
                            found.iter().any(|(found, _)| *found == fixture)
                        }
                        Some(FixtureLookup::Request | FixtureLookup::Undetermined(_)) => true,
                    }
            })
    })
}

/// whether one of the fixtures `nearer`, found by `name` for the tests collected under `node` in
/// place of `fixture`, may hand `fixture` the parameter pytest passes the name: one that may ask for
/// the fixture it overrides, as `asks_for_name` says, where that one is `fixture` or may hand it on
/// in turn, or is not known
///
/// each fixture it overrides is registered before it, so the chain ends where the lookup runs out of
/// registrations; a fixture met again, as one registered twice is, ends it too
fn may_hand_on<'db>(
    db: &'db dyn Db,
    node: &CollectionNode<'db>,
    nearer: &[Definition<'db>],
    fixture: Definition<'db>,
    name: &Name,
    asks_for_name: &dyn Fn(Definition<'db>, &Name) -> bool,
) -> bool {
    let mut pending: Vec<Definition<'db>> = nearer.to_vec();
    let mut seen: Vec<Definition<'db>> = Vec::new();
    while let Some(other) = pending.pop() {
        if seen.contains(&other) {
            continue;
        }
        seen.push(other);
        if !asks_for_name(other, name) {
            continue;
        }
        match overridden_fixture(db, node, other, name) {
            // a plugin's fixture overrides none of the project's
            None | Some(FixtureLookup::Missing) => {}
            Some(FixtureLookup::Found(found)) => {
                for (overridden, _) in &found {
                    if *overridden == fixture {
                        return true;
                    }
                    pending.push(*overridden);
                }
            }
            Some(FixtureLookup::Request | FixtureLookup::Undetermined(_)) => return true,
        }
    }
    false
}

/// whether a fixture declares `params`, with which pytest refuses to set it up for a test that
/// does not parametrize it (`FixtureRequest._compute_fixture_value`)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ParamsDeclaration {
    /// it declares none, or `params=None`
    None,
    /// it declares a list or a tuple of them
    Certain,
    /// it may declare some
    Maybe,
}

impl ParamsDeclaration {
    /// what one of two fixtures that are equally viable declares
    pub(super) fn or(self, other: Self) -> Self {
        match (self, other) {
            (Self::None, Self::None) => Self::None,
            (Self::Certain, Self::Certain) => Self::Certain,
            _ => Self::Maybe,
        }
    }
}

/// whether the fixture `definition` declares `params`
pub(super) fn params_declaration<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
) -> ParamsDeclaration {
    let DefinitionKind::Function(_) = definition.kind(db) else {
        return ParamsDeclaration::Maybe;
    };
    let parsed = parsed_module(db, definition.python_file(db)).load(db);
    let Some(decorator) = fixture_decorator(db, definition, &parsed) else {
        return ParamsDeclaration::Maybe;
    };
    let FixtureDecorator::Called(arguments) = decorator else {
        return ParamsDeclaration::None;
    };
    if arguments
        .keywords
        .iter()
        .any(|keyword| keyword.arg.is_none())
    {
        return ParamsDeclaration::Maybe;
    }
    // `params` is keyword-only
    match arguments
        .find_keyword("params")
        .map(|keyword| &keyword.value)
    {
        None => ParamsDeclaration::None,
        Some(params) if params.is_none_literal_expr() => ParamsDeclaration::None,
        Some(ast::Expr::List(_) | ast::Expr::Tuple(_)) => ParamsDeclaration::Certain,
        Some(_) => ParamsDeclaration::Maybe,
    }
}

/// the `params` a fixture declares
#[derive(Debug, Clone, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(super) enum DeclaredParams<'db> {
    None,
    /// the values they pass `request.param`
    Values(Vec<PassedValue<'db>>),
}

/// the `params` the fixture `definition` declares, `None` where they are not read
fn fixture_params<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
) -> Option<DeclaredParams<'db>> {
    // `fixture(params=...)(function)`, as pytest-mock declares its fixtures, is not read
    let DefinitionKind::Function(_) = definition.kind(db) else {
        return None;
    };
    let parsed = parsed_module(db, definition.python_file(db)).load(db);
    let FixtureDecorator::Called(arguments) = fixture_decorator(db, definition, &parsed)? else {
        return Some(DeclaredParams::None);
    };
    if arguments
        .keywords
        .iter()
        .any(|keyword| keyword.arg.is_none())
    {
        return None;
    }
    let params = match arguments.find_keyword("params") {
        None => return Some(DeclaredParams::None),
        Some(keyword) if keyword.value.is_none_literal_expr() => {
            return Some(DeclaredParams::None);
        }
        Some(keyword) => displayed_elements(&keyword.value)?,
    };
    if params.is_empty() {
        return None;
    }
    let options = IdOptions::default();
    let reader = Reader {
        db,
        env: ProgramEnvironment::from_file(definition.program_file(db)),
        file: definition.program_file(db),
        function: None,
        options: &options,
        long_strings: LongStrings::Kept,
    };
    let mut values = Vec::with_capacity(params.len());
    for param in params {
        let [value] = reader.set_values(definition, param, 1, true)?[..] else {
            return None;
        };
        values.push(passed_value(&reader, definition, param, value, true)?);
    }
    Some(DeclaredParams::Values(values))
}

/// the `params` the fixture `fixture` declares, which pass its `request.param`, as an item that
/// sets it up is verified: `None` where they are not read
#[salsa::tracked(returns(ref), heap_size = ruff_memory_usage::heap_size)]
pub(super) fn declared_params<'db>(
    db: &'db dyn Db,
    fixture: Definition<'db>,
) -> Option<DeclaredParams<'db>> {
    let _home = super::project::HomeComputation::enter("pytest::values::declared_params");
    fixture_params(db, fixture)
}

/// whether a `pytest_generate_tests` hook other than pytest's own may parametrize a test collected
/// from `module` under `classes`, innermost first, and so pass a fixture its parameter: one of the
/// module, of its innermost class, of a `conftest.py` that serves it, or of a plugin that is not
/// read or other than the pytest-asyncio releases whose hook parametrizes a name of its own
fn hooks_may_parametrize<'db>(
    db: &'db dyn Db,
    module: ProgramFile<'db>,
    classes: &[Definition<'db>],
) -> bool {
    hooks_may_parametrize_at_home(db, module, classes)
        || session_may_change_cases(db, module.program(db))
}

/// [`hooks_may_parametrize`], read off the home of a test of `module` collected under `classes`
/// alone: the hooks of the module, its innermost class, the conftests above it and the session's
/// plugins
fn hooks_may_parametrize_at_home<'db>(
    db: &'db dyn Db,
    module: ProgramFile<'db>,
    classes: &[Definition<'db>],
) -> bool {
    module_hook_effects(db, module).is_some()
        || classes.first().is_some_and(|class| {
            original_class_type(db, *class)
                .is_none_or(|class| class_hook_effects(db, class).is_some())
        })
        || searched_conftests(db, module).iter().any(|(conftest, _)| {
            implements_hook(db, PluginScope::Module(*conftest), GENERATE_TESTS_HOOK)
        })
        || session_plugins(db, module).iter().any(|session| {
            session.unreadable().is_some() || session.plugins_unread() || session.has_case_hooks()
        })
}
