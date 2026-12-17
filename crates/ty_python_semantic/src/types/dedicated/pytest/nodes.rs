//! the nodes pytest collects tests under, which their fixture requests are looked up from
//!
//! pytest looks a test's requests up from the node it collects the test under: the classes it
//! collects the test through, the module it collects it from, that module's `conftest.py` files and
//! the session's plugins. the fixtures the test uses look their own requests up from the same node,
//! not from where they are declared. one function may be collected under several nodes:
//!
//! ```py
//! # test_base.py
//! @pytest.fixture
//! def impl() -> int: ...
//!
//! class TestBase:
//!     def test_impl(self, impl): ...  # `TestBase::test_impl` is given an `int`
//!
//! class TestStr(TestBase):
//!     @pytest.fixture
//!     def impl(self) -> str: ...  # `TestStr::test_impl` is given a `str`
//!
//! # test_other.py
//! from test_base import TestBase  # collected again, under `test_other.py::TestBase`
//! ```
//!
//! pytest collects every attribute of a test module that its `python_functions` names and that is
//! a function, and every one its `python_classes` names that is a class it collects tests from,
//! however the module came to hold it (see [`super::collection::CollectionConventions`]). from a
//! class it collects every attribute named so that the class has through its hierarchy, a nested
//! class among them. this module reads those attributes for every test module of the project,
//! following imports to what they import
//!
//! a value the checker cannot see, such as a class's base that is not known or an attribute typed
//! `Any`, holds only what it cannot see, as `Any` does everywhere else: it is never taken to be one
//! of the project's tests or test classes. so it adds no node to any test or fixture, and the tests
//! it does hold stay untyped where a lookup has to go through it

use ruff_db::files::{
    File, FilePath, directory_listing, system_path_to_directory, system_path_to_file,
};
use ruff_db::parsed::parsed_module;
use ruff_db::system::{SystemPath, SystemPathBuf};
use ruff_python_ast::name::Name;
use ruff_python_ast::{self as ast};
use ruff_text_size::Ranged;
use rustc_hash::{FxHashMap, FxHashSet};
use ty_module_resolver::{
    ImportingFile, KnownModule, ModuleName, file_to_module, resolve_module, resolve_real_module,
    resolve_real_module_confident,
};
use ty_python_core::definition::{Definition, DefinitionKind, DefinitionState};

use ty_python_core::scope::{NodeWithScopeRef, ScopeId, ScopeKind};
use ty_python_core::{
    BindingWithConstraintsIterator, Program, ProgramFile, global_scope, place_table,
    semantic_index, use_def_map,
};

use super::applied::{AppliedMarks, decorator_applied, pytestmark_applied, scope_applied};
use super::arguments::decorators_may_mark;
use super::closure::{ANYIO_BACKEND, MarkUses, mark_usefixtures, pytestmark_usefixtures};
use super::collection::{
    CollectionConventions, CollectionReading, PytestTestKind, TestFlag, assigned_test_flag,
    class_collection_kind, collection_conventions, defined_test_flag, fnmatch,
    is_excluded_test_function, is_pytest_test_file, merged_conventions,
};
use super::config::{
    ConfiguredControls, LeftOut, PluginArgument, PluginControls, Positional, PytestConfiguration,
    Selection, project_root, pytest_configurations,
};
use super::fixtures::{
    FixtureSearchScope, autouse_fixtures, declared_parameter_names, enclosing_classes,
    fixture_declaration, fixture_name_candidates, scope_autouse_fixtures, unread_fixtures,
};
use super::generated::{AddedFixtureNames, HookEffects, class_hook_effects, module_hook_effects};
use super::plugins::{
    AsyncioItems, ITEM_HOOK, PluginScope, SessionPlugins, binds_symbol, implements_hook,
    is_hookimpl_marker, is_instance_of, module_class, module_hook_definitions, pluggy_class,
    session_plugins, specnamed_hooks,
};
use super::{COLLECTED_EXTENSIONS, decorator_direct_names, marking_classes_of, searched_conftests};
use crate::place::definitions::DefinitionResolution;
use crate::reachability::ReachabilityConstraintsExtension;
use crate::types::infer::original_class_type;
use crate::types::{
    ClassBase, ClassLiteral, KnownClass, ProgramEnvironment, Type, binding_type,
    may_exist_at_runtime,
};
use crate::{Db, FxIndexMap, FxIndexSet};

/// a node pytest collects tests under
#[derive(Debug, Clone, Eq, PartialEq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct CollectionNode<'db> {
    /// the test module
    pub(super) module: ProgramFile<'db>,
    /// the classes, innermost first, empty for a test of the module itself
    pub(super) classes: Box<[Definition<'db>]>,
    /// the bindings pytest finds each of `classes` through, the attributes of the module or of the
    /// class around it, whose names make the node's id: a `class` statement, an import or an
    /// assignment
    pub(super) bindings: Box<[Definition<'db>]>,
    /// a class the checker cannot see is collected around the innermost of `classes`, deriving
    /// from it, or around one of the classes it is nested in: its attributes may give a test any
    /// fixture
    pub(super) open: bool,
}

/// the names a `parametrize` mark of a test may pass to it directly
#[derive(Debug, Clone, Default, Eq, PartialEq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct DirectNames {
    /// any name
    any: bool,
    names: Box<[Name]>,
}

impl DirectNames {
    pub(super) fn may_pass(&self, name: &Name) -> bool {
        self.any || self.names.contains(name)
    }
}

/// the tests collected under one node
#[derive(Debug, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct NodeTests<'db> {
    node: CollectionNode<'db>,
    /// the functions collected, by the definitions of their `def`s, each with whether pytest
    /// certainly collects it there (see [`Collected`])
    tests: Box<[(Definition<'db>, bool)]>,
}

impl<'db> NodeTests<'db> {
    pub(super) fn node(&self) -> &CollectionNode<'db> {
        &self.node
    }

    /// the functions collected, by the definitions of their `def`s
    pub(super) fn tests(&self) -> impl Iterator<Item = Definition<'db>> + '_ {
        self.tests.iter().map(|(test, _)| *test)
    }

    /// the functions collected, each with whether pytest certainly collects it there
    pub(super) fn tests_with_certainty(
        &self,
    ) -> impl Iterator<Item = (Definition<'db>, bool)> + '_ {
        self.tests.iter().copied()
    }
}

/// the tests pytest collects from one module, under each node
#[derive(Debug, Default, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct ModuleCollection<'db> {
    pub(super) nodes: Box<[NodeTests<'db>]>,
}

/// what a binding pytest may collect a test from holds
#[derive(Debug, Clone, Copy, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
enum Collected<'db> {
    Function(Definition<'db>),
    Class(Definition<'db>),
    /// a class the checker cannot see, deriving from this one: `type[Base]`, or a class `type`
    /// makes with more than one base or attributes of its own
    Subclass(Definition<'db>),
}

/// what a binding holds, with whether it certainly holds it: a binding only some paths reach, or
/// one of the types a union says it may hold, may hold something else. a test found through one
/// is collected there only maybe, which types its requests but never fails them (see
/// [`test_nodes`])
type Held<'db> = (Collected<'db>, bool);

/// the tests pytest collects from `file`, a module named as a test module, under each node
///
/// reading a binding that is not a `def`, a `class` or an import infers it, which may infer the
/// body of a test whose requests are looked up among these very nodes. a module that collects
/// nothing is the fixpoint's start
pub(super) fn module_collection<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
) -> &'db ModuleCollection<'db> {
    super::project::assert_outside_home("pytest::nodes::module_collection");
    module_collection_query(db, file)
}

/// see [`module_collection`]
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _| ModuleCollection::default(),
    heap_size = ruff_memory_usage::heap_size,
)]
fn module_collection_query<'db>(db: &'db dyn Db, file: ProgramFile<'db>) -> ModuleCollection<'db> {
    if !is_pytest_test_file(db, file) {
        return ModuleCollection::default();
    }
    collect_module(db, file)
}

/// the tests pytest collects from `file` when a run names it on its command line, which pytest
/// collects whatever its name, by the `python_functions` and `python_classes` that apply to it
pub(super) fn module_collection_when_named<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
) -> &'db ModuleCollection<'db> {
    if is_pytest_test_file(db, file) {
        module_collection(db, file)
    } else {
        unnamed_module_collection(db, file)
    }
}

/// the tests pytest collects from `file`, a module not named as a test module, when a run names
/// it (see [`module_collection_when_named`])
fn unnamed_module_collection<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
) -> &'db ModuleCollection<'db> {
    super::project::assert_outside_home("pytest::nodes::unnamed_module_collection");
    unnamed_module_collection_query(db, file)
}

/// see [`unnamed_module_collection`]
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _| ModuleCollection::default(),
    heap_size = ruff_memory_usage::heap_size,
)]
fn unnamed_module_collection_query<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
) -> ModuleCollection<'db> {
    collect_module(db, file)
}

/// the tests pytest collects from `file` under each node, whatever its name
fn collect_module<'db>(db: &'db dyn Db, file: ProgramFile<'db>) -> ModuleCollection<'db> {
    let mut collector = Collector {
        db,
        module: file,
        nodes: Vec::new(),
    };
    let scope = global_scope(db, file);
    let table = place_table(db, scope);
    let mut module_node = PendingNode::default();
    let use_def = use_def_map(db, scope);
    for (symbol, bindings) in use_def.all_end_of_scope_symbol_bindings() {
        let name = table.symbol(symbol).name();
        let resolution = DefinitionResolution::from_bindings(db, bindings);
        let certain = binds_one_value(db, use_def.end_of_scope_symbol_bindings(symbol));
        collector.collect_attribute(
            &mut module_node,
            Enclosing {
                classes: &[],
                bindings: &[],
                open: false,
            },
            name,
            resolution.definitions(),
            certain,
        );
    }
    collector.finish(module_node, Box::default(), Box::default(), false);
    ModuleCollection {
        nodes: collector.nodes.into_boxed_slice(),
    }
}

/// whether `bindings`, the bindings of a name at the end of its scope, certainly leave it bound to
/// one value: every path that reaches the end binds it, and by the same definition
pub(super) fn binds_one_value<'db>(
    db: &'db dyn Db,
    mut bindings: BindingWithConstraintsIterator<'_, 'db>,
) -> bool {
    let mut defined = None;
    while let Some(binding) = bindings.next() {
        if bindings
            .reachability_constraints()
            .evaluate(db, bindings.predicates(), binding.reachability_constraint)
            .is_always_false()
        {
            continue;
        }
        match binding.binding {
            DefinitionState::Defined(definition)
                if !definition.kind(db).is_loop_header()
                    && defined.is_none_or(|defined| defined == definition) =>
            {
                defined = Some(definition);
            }
            _ => return false,
        }
    }
    defined.is_some()
}

/// the tests of a node, as the collector finds them, each with whether it is certainly collected
#[derive(Default)]
struct PendingNode<'db> {
    tests: Vec<(Definition<'db>, bool)>,
}

struct Collector<'db> {
    db: &'db dyn Db,
    module: ProgramFile<'db>,
    nodes: Vec<NodeTests<'db>>,
}

/// the classes a node's tests are collected under, innermost first, with the bindings pytest finds
/// them through and whether a class that is not seen is among them (see [`CollectionNode`])
#[derive(Clone, Copy)]
struct Enclosing<'a, 'db> {
    classes: &'a [Definition<'db>],
    bindings: &'a [Definition<'db>],
    open: bool,
}

impl<'db> Collector<'db> {
    /// collects what the attribute `name` of a module or class, bound by `bindings`, gives the node
    /// `node`, whose classes are those of `enclosing`
    fn collect_attribute(
        &mut self,
        node: &mut PendingNode<'db>,
        enclosing: Enclosing<'_, 'db>,
        name: &Name,
        bindings: &[Definition<'db>],
        certain: bool,
    ) {
        let classes = enclosing.classes;
        let db = self.db;
        let conventions = collection_conventions(db, self.module);
        let is_function_name = conventions.collects_function_name(name);
        let is_class_name = conventions.collects_class_name(name);
        let assigned_flag = bindings
            .first()
            .and_then(|binding| assigned_test_flag(db, binding.scope(db), name));
        // a value whose `__test__` is `True` is collected whatever its name: a function flagged
        // here or where it is defined, or a class
        if !is_function_name
            && !is_class_name
            && assigned_flag != Some(TestFlag::Collected)
            && !bindings.iter().any(|binding| {
                matches!(
                    binding.kind(db),
                    DefinitionKind::Class(_) | DefinitionKind::ImportFrom(_)
                )
            })
        {
            return;
        }
        let mut values = Vec::new();
        for binding in bindings {
            if may_exist_at_runtime(db, *binding) {
                let mut held = Vec::new();
                // a binding of what a mark that may skip is applied to
                let certain = certain && !binding_applies_skip(db, *binding, name);
                collected_values(db, *binding, &mut FxHashSet::default(), certain, &mut held);
                values.extend(
                    held.into_iter()
                        .map(|(value, certain)| (value, certain, *binding)),
                );
            }
        }
        for (value, certain, binding) in values {
            match value {
                Collected::Function(function) => {
                    let collected =
                        match assigned_flag.unwrap_or_else(|| defined_test_flag(db, function)) {
                            TestFlag::Collected => true,
                            TestFlag::LeftOut => false,
                            TestFlag::ByName => is_function_name,
                        };
                    if collected
                        && fixture_declaration(db, function).is_none()
                        && !is_excluded_test_function(db, function)
                    {
                        match node.tests.iter_mut().find(|(test, _)| *test == function) {
                            Some((_, collected)) => *collected |= certain,
                            None => node.tests.push((function, certain)),
                        }
                    }
                }
                Collected::Class(class) => {
                    // a falsy `__test__` the scope gives the class after its body leaves it out,
                    // and one whose truthiness is not known may
                    let certain = match assigned_flag {
                        Some(TestFlag::LeftOut) => continue,
                        Some(TestFlag::ByName) => false,
                        Some(TestFlag::Collected) | None => certain,
                    };
                    // pytest finds a class again inside itself through a nested class bound to one
                    // that encloses it, and recurses until it fails with a `RecursionError`, so the
                    // walk is not taken again
                    if !classes.contains(&class)
                        && class_collection_kind(db, class, name, CollectionReading::Check)
                            == Some(PytestTestKind::Pytest)
                    {
                        self.collect_class(class, binding, enclosing, certain);
                    }
                }
                // a class that is not seen may be collected by its name, whatever its base, which
                // it may make concrete, and never certainly
                Collected::Subclass(class) => {
                    if assigned_flag == Some(TestFlag::LeftOut) {
                        continue;
                    }
                    if !classes.contains(&class)
                        && is_class_name
                        && class_collection_kind(db, class, name, CollectionReading::Check)
                            != Some(PytestTestKind::StdlibUnittest)
                    {
                        let enclosing = Enclosing {
                            open: true,
                            ..enclosing
                        };
                        self.collect_class(class, binding, enclosing, false);
                    }
                }
            }
        }
    }

    /// collects the tests of `class`, found through `binding` inside the classes of `outer`, which
    /// pytest certainly finds there when `certain`. an `open` `outer` says a class that is not seen
    /// derives from `class` or encloses it (see [`CollectionNode::open`])
    fn collect_class(
        &mut self,
        class: Definition<'db>,
        binding: Definition<'db>,
        outer: Enclosing<'_, 'db>,
        certain: bool,
    ) {
        let db = self.db;
        let open = outer.open;
        let classes: Box<[Definition<'db>]> = std::iter::once(class)
            .chain(outer.classes.iter().copied())
            .collect();
        let node_bindings: Box<[Definition<'db>]> = std::iter::once(binding)
            .chain(outer.bindings.iter().copied())
            .collect();
        let mut node = PendingNode::default();
        let Some(class_type) = original_class_type(db, class) else {
            return;
        };
        // pytest reads the attributes of each class of the hierarchy in turn, the first one found
        // under a name shadowing the others
        let mut seen: FxHashSet<&Name> = FxHashSet::default();
        let scopes: Vec<_> = class_type
            .iter_mro(db)
            .filter_map(ClassBase::into_class)
            .filter(|base| !base.is_object(db))
            .filter_map(|base| base.static_class_literal_and_specialization(db))
            .map(|(base, _)| base.body_scope(db))
            .collect();
        let tables: Vec<_> = scopes
            .iter()
            .map(|scope| (place_table(db, *scope), use_def_map(db, *scope)))
            .collect();
        for (table, use_def) in &tables {
            for (symbol, bindings) in use_def.all_end_of_scope_symbol_bindings() {
                let name = table.symbol(symbol).name();
                let resolution = DefinitionResolution::from_bindings(db, bindings);
                if resolution.definitions().is_empty() || !seen.insert(name) {
                    continue;
                }
                let certain =
                    certain && binds_one_value(db, use_def.end_of_scope_symbol_bindings(symbol));
                self.collect_attribute(
                    &mut node,
                    Enclosing {
                        classes: &classes,
                        bindings: &node_bindings,
                        open,
                    },
                    name,
                    resolution.definitions(),
                    certain,
                );
            }
        }
        self.finish(node, classes, node_bindings, open);
    }

    fn finish(
        &mut self,
        node: PendingNode<'db>,
        classes: Box<[Definition<'db>]>,
        bindings: Box<[Definition<'db>]>,
        open: bool,
    ) {
        if node.tests.is_empty() {
            return;
        }
        self.nodes.push(NodeTests {
            node: CollectionNode {
                module: self.module,
                classes,
                bindings,
                open,
            },
            tests: node.tests.into_boxed_slice(),
        });
    }
}

/// the names the `parametrize` marks of the tests collected under the node at `position` among
/// the nodes of `module` may pass them directly
fn node_direct_names<'db>(
    db: &'db dyn Db,
    module: ProgramFile<'db>,
    position: usize,
) -> &'db DirectNames {
    super::project::assert_outside_home("pytest::nodes::node_direct_names");
    node_direct_names_query(db, module, position)
}

/// see [`node_direct_names`]
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _, _| DirectNames { any: true, names: Box::default() },
    heap_size = ruff_memory_usage::heap_size,
)]
fn node_direct_names_query<'db>(
    db: &'db dyn Db,
    module: ProgramFile<'db>,
    position: usize,
) -> DirectNames {
    let env = ProgramEnvironment::from_file(module);
    let node = module_collection(db, module).nodes.get(position);
    // the marks of a class that is not seen may pass any name
    if node.is_some_and(|node| node.node.open) {
        return DirectNames {
            any: true,
            names: Box::default(),
        };
    }
    let mut names: Vec<Name> = Vec::new();
    for test in node
        .into_iter()
        .flat_map(|node| &node.tests)
        .map(|(test, _)| test)
    {
        let Some(direct) = decorator_direct_names(db, &env, *test) else {
            return DirectNames {
                any: true,
                names: Box::default(),
            };
        };
        for name in direct {
            if !names.contains(&name) {
                names.push(name);
            }
        }
    }
    DirectNames {
        any: false,
        names: names.into_boxed_slice(),
    }
}

/// pushes onto `out` what `binding`, a binding of a module or class pytest may collect a test
/// from, holds. `visited` holds the imports followed so far: a name only a cycle of imports binds
/// is never bound at runtime
fn collected_values<'db>(
    db: &'db dyn Db,
    binding: Definition<'db>,
    visited: &mut FxHashSet<Definition<'db>>,
    certain: bool,
    out: &mut Vec<Held<'db>>,
) {
    if !visited.insert(binding) {
        return;
    }
    match binding.kind(db) {
        DefinitionKind::Function(_) => out.push((Collected::Function(binding), certain)),
        DefinitionKind::Class(_) => out.push((Collected::Class(binding), certain)),
        // a module is neither
        DefinitionKind::Import(_) => {}
        DefinitionKind::ImportFrom(import) => {
            let module = parsed_module(db, binding.python_file(db)).load(db);
            let imported = import.alias(&module).name.id.clone();
            follow_import(
                db,
                binding,
                import.import(&module),
                &imported,
                visited,
                certain,
                out,
            );
        }
        DefinitionKind::StarImport(import) => {
            let Some(symbol) = binding.place(db).as_symbol() else {
                return;
            };
            let module = parsed_module(db, binding.python_file(db)).load(db);
            let imported = place_table(db, binding.scope(db))
                .symbol(symbol)
                .name()
                .clone();
            follow_import(
                db,
                binding,
                import.import(&module),
                &imported,
                visited,
                certain,
                out,
            );
        }
        _ => {
            // one of the types a union says the binding may hold may not be what it holds
            let held = collected_by_type(db, binding);
            let certain = certain && held.len() == 1 && !binding_may_hold_more(db, binding);
            out.extend(held.iter().map(|collected| (*collected, certain)));
        }
    }
}

/// pushes onto `out` what `from ... import imported` binds, read off the module it imports from
fn follow_import<'db>(
    db: &'db dyn Db,
    binding: Definition<'db>,
    import: &ast::StmtImportFrom,
    imported: &Name,
    visited: &mut FxHashSet<Definition<'db>>,
    certain: bool,
    out: &mut Vec<Held<'db>>,
) {
    let program_file = binding.program_file(db);
    let importing_file =
        ImportingFile::File(program_file.file(db), program_file.resolver_environment(db));
    // a module that cannot be read holds only what cannot be seen
    let Ok(module_name) = ModuleName::from_import_statement(db, importing_file, import) else {
        return;
    };
    let Some(file) =
        resolve_real_module(db, importing_file, &module_name).and_then(|module| module.file(db))
    else {
        return;
    };
    let file = ProgramFile::new(db, file, program_file.program(db));
    // `from module import name` takes the attribute the module binds, and only without one imports
    // the submodule of that name
    let scope = global_scope(db, file);
    let table = place_table(db, scope);
    if let Some(symbol) = table
        .symbol_id(imported)
        .filter(|symbol| table.symbol(*symbol).is_bound())
    {
        let use_def = use_def_map(db, scope);
        let resolution =
            DefinitionResolution::from_bindings(db, use_def.end_of_scope_symbol_bindings(symbol));
        let certain = certain && binds_one_value(db, use_def.end_of_scope_symbol_bindings(symbol));
        for source in resolution.definitions() {
            if may_exist_at_runtime(db, *source) {
                collected_values(db, *source, visited, certain, out);
            }
        }
    }
}

/// whether `binding` may hold something other than what [`collected_by_type`] finds: its type is a
/// union, of which it holds one element
fn binding_may_hold_more<'db>(db: &'db dyn Db, binding: Definition<'db>) -> bool {
    matches!(held_type(db, binding), Type::Union(_))
}

/// the type of what `binding` holds at runtime: what it binds, whatever a declaration of the name
/// says, as `TestBase = None` binds `None` though `class TestBase` declares the name, and so do an
/// unpacking, a `for` or `with` target, a walrus and a `match` capture
fn held_type<'db>(db: &'db dyn Db, binding: Definition<'db>) -> Type<'db> {
    let parsed = parsed_module(db, binding.python_file(db)).load(db);
    let target = match binding.kind(db) {
        DefinitionKind::Assignment(assignment) if assignment.unpack().is_none() => {
            return crate::types::definition_expression_type(
                db,
                binding,
                assignment.value(&parsed),
            );
        }
        DefinitionKind::Assignment(assignment) => assignment.target(&parsed),
        DefinitionKind::AnnotatedAssignment(assignment) => match assignment.value(&parsed) {
            Some(value) => return crate::types::definition_expression_type(db, binding, value),
            None => return binding_type(db, binding),
        },
        DefinitionKind::For(for_statement) => for_statement.target(&parsed),
        DefinitionKind::WithItem(with_item) => with_item.target(&parsed),
        DefinitionKind::NamedExpression(named) => &named.node(&parsed).target,
        // what the subject holds where the pattern matches it
        DefinitionKind::MatchPattern(pattern) => {
            let env = ProgramEnvironment::from_file(binding.program_file(db));
            return crate::types::narrow::pattern_success_types_in(db, &env, pattern.predicate())
                .binding_type(binding.place(db));
        }
        _ => return binding_type(db, binding),
    };
    crate::types::definition_expression_type(db, binding, target)
}

/// what `binding` holds, read off its type: the functions and classes it may be. a type the
/// checker cannot see into holds none of the project's
///
/// inferring the binding may infer the body of a test whose requests are looked up among the
/// nodes of this very module, so the two meet in a cycle. a binding that holds nothing is the
/// fixpoint's start
#[salsa::tracked(
    returns(deref),
    cycle_initial = |_, _, _, _| Box::default(),
    heap_size = ruff_memory_usage::heap_size,
)]
fn collected_by_type<'db>(db: &'db dyn Db, binding: Definition<'db>) -> Box<[Collected<'db>]> {
    let _home = super::project::HomeComputation::enter("pytest::nodes::collected_by_type");
    let ty = held_type(db, binding);
    let elements = match ty {
        Type::Union(union) => union.elements(db).to_vec(),
        ty => vec![ty],
    };
    let env = ProgramEnvironment::from_file(binding.program_file(db));
    let mut collected = Vec::new();
    for element in elements {
        match element {
            Type::FunctionLiteral(function) => {
                collected.push(Collected::Function(function.definition(db)));
            }
            Type::BoundMethod(method) => {
                if let Some(function) = method.function(db) {
                    collected.push(Collected::Function(function.definition(db)));
                }
            }
            Type::ClassLiteral(ClassLiteral::Static(class)) => {
                collected.push(Collected::Class(class.definition(db)));
            }
            // `type(name, (Base,), {})` holds what `Base` does and nothing else, while a class
            // `type` makes with attributes of its own or more bases derives from each base
            Type::ClassLiteral(ClassLiteral::Dynamic(class)) => {
                let bases: Vec<_> = class
                    .explicit_bases(db)
                    .iter()
                    .filter_map(|base| match base {
                        Type::ClassLiteral(ClassLiteral::Static(base)) => Some(base.definition(db)),
                        _ => None,
                    })
                    .collect();
                match &*bases {
                    [base]
                        if class.explicit_bases(db).len() == 1
                            && class.members(db).is_empty()
                            && !class.has_dynamic_namespace(db) =>
                    {
                        collected.push(Collected::Class(*base));
                    }
                    bases => collected.extend(bases.iter().map(|base| Collected::Subclass(*base))),
                }
            }
            // a class of the type may be any subclass
            Type::SubclassOf(subclass) => {
                if let Some(class) = subclass
                    .subclass_of()
                    .into_class(db, &env)
                    .and_then(|class| class.class_literal(db).as_static())
                {
                    collected.push(Collected::Subclass(class.definition(db)));
                }
            }
            _ => {}
        }
    }
    collected.into_boxed_slice()
}

/// every test module of the project and the nodes its tests are collected under, with an index of
/// which nodes collect each test and which see each class
#[derive(Debug, Default, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct ProjectCollection<'db> {
    /// the test modules, in the order they are found
    modules: Box<[ProgramFile<'db>]>,
    /// the nodes that collect each function, each with whether pytest's default run certainly
    /// collects the function there and sets its fixtures up
    tests: FxHashMap<Definition<'db>, Box<[(CollectionNode<'db>, bool)]>>,
    /// for each class, the nodes collected under a class whose hierarchy holds it, by module and
    /// position among the module's nodes
    seeing: FxHashMap<Definition<'db>, Box<[(ProgramFile<'db>, usize)]>>,
}

/// the tests of every test module below the project's first-party roots (see
/// [`ProjectCollection`])
fn project_collection<'db>(db: &'db dyn Db, program: Program<'db>) -> &'db ProjectCollection<'db> {
    super::project::assert_outside_home("pytest::nodes::project_collection");
    project_collection_query(db, program)
}

/// see [`project_collection`]
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _| ProjectCollection::default(),
    heap_size = ruff_memory_usage::heap_size,
)]
fn project_collection_query<'db>(db: &'db dyn Db, program: Program<'db>) -> ProjectCollection<'db> {
    let modules = collected_test_modules(db, program);

    let mut tests: FxHashMap<Definition<'db>, FxIndexMap<CollectionNode<'db>, bool>> =
        FxHashMap::default();
    let mut seeing: FxHashMap<Definition<'db>, Vec<(ProgramFile<'db>, usize)>> =
        FxHashMap::default();
    for module in modules {
        // a module a run may leave out is collected only maybe
        let configurations = module_configurations(db, *module);
        let module_certain = configurations
            .as_deref()
            .is_some_and(|configurations| !module_may_be_left_out(db, *module, configurations));
        let django_tags = DjangoTags::of(db, *module);
        let asyncio_items = session_plugins(db, *module)
            .iter()
            .map(|session| session.item_hooks().asyncio)
            .max()
            .unwrap_or_default();
        for (position, node) in module_collection(db, *module).nodes.iter().enumerate() {
            let node_certain = module_certain && !django_tags.may_mark(db, &node.node);
            for (test, certain) in &node.tests {
                let certain = *certain
                    && node_certain
                    && !asyncio_may_not_run(db, asyncio_items, &node.node, *test)
                    && !may_be_skipped(db, &node.node, *test)
                    && configurations.as_deref().is_some_and(|configurations| {
                        !may_be_deselected(db, &node.node, *test, configurations)
                    });
                let collected = tests
                    .entry(*test)
                    .or_default()
                    .entry(node.node.clone())
                    .or_default();
                *collected |= certain;
            }
            let mut seen = FxHashSet::default();
            for class in &node.node.classes {
                for class in visible_hierarchy(db, *class) {
                    if seen.insert(class) {
                        seeing.entry(class).or_default().push((*module, position));
                    }
                }
            }
        }
    }

    let mut tests: FxHashMap<_, Box<[_]>> = tests
        .into_iter()
        .map(|(test, nodes)| (test, nodes.into_iter().collect()))
        .collect();
    tests.shrink_to_fit();
    let mut seeing: FxHashMap<_, Box<[_]>> = seeing
        .into_iter()
        .map(|(class, nodes)| (class, nodes.into_boxed_slice()))
        .collect();
    seeing.shrink_to_fit();
    ProjectCollection {
        modules: modules.into(),
        tests,
        seeing,
    }
}

/// for each file, the test modules other than it that collect a test it defines, or a test under a
/// class it defines, whose marks it may then write
pub(super) fn collected_elsewhere<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
) -> &'db FxHashMap<ProgramFile<'db>, Box<[ProgramFile<'db>]>> {
    super::project::assert_outside_home("pytest::nodes::collected_elsewhere");
    collected_elsewhere_query(db, program)
}

/// see [`collected_elsewhere`]
#[salsa::tracked(returns(ref), heap_size = ruff_memory_usage::heap_size)]
fn collected_elsewhere_query<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
) -> FxHashMap<ProgramFile<'db>, Box<[ProgramFile<'db>]>> {
    let mut elsewhere: FxHashMap<ProgramFile<'db>, FxIndexSet<ProgramFile<'db>>> =
        FxHashMap::default();
    for module in collected_test_modules(db, program) {
        for node_tests in &module_collection(db, *module).nodes {
            let node = node_tests.node();
            for test in node_tests.tests() {
                let defining = std::iter::once(test.program_file(db))
                    .chain(node.classes.iter().map(|class| class.program_file(db)));
                for file in defining {
                    if file != node.module {
                        elsewhere.entry(file).or_default().insert(node.module);
                    }
                }
            }
        }
    }
    let mut elsewhere: FxHashMap<_, Box<[_]>> = elsewhere
        .into_iter()
        .map(|(file, modules)| (file, modules.into_iter().collect()))
        .collect();
    elsewhere.shrink_to_fit();
    elsewhere
}

/// whether pytest-asyncio's item hook, replacing the items of `items`, may have pytest not run
/// `test` collected under `node`: the item it makes for an asynchronous generator function has an
/// `xfail(run=False)` mark (see [`super::plugins::ItemHooks`])
fn asyncio_may_not_run<'db>(
    db: &'db dyn Db,
    items: AsyncioItems,
    node: &CollectionNode<'db>,
    test: Definition<'db>,
) -> bool {
    if items == AsyncioItems::None {
        return false;
    }
    let DefinitionKind::Function(function) = test.kind(db) else {
        return true;
    };
    let parsed = parsed_module(db, test.python_file(db)).load(db);
    let function = function.node(&parsed);
    let index = semantic_index(db, test.program_file(db));
    function.is_async
        && index
            .node_scope(NodeWithScopeRef::Function(function))
            .is_generator_function(index)
        && (items == AsyncioItems::All
            || test_applied_marks(db, node, test)
                .names()
                .is_none_or(|names| names.iter().any(|name| name == "asyncio")))
}

/// the test modules a run of pytest with no path given finds below the project's first-party
/// roots, in the order it finds them (see [`walks`])
pub(super) fn collected_test_modules<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
) -> &'db [ProgramFile<'db>] {
    super::project::assert_outside_home("pytest::nodes::collected_test_modules");
    collected_test_modules_query(db, program)
}

/// see [`collected_test_modules`]
#[salsa::tracked(returns(deref), heap_size = ruff_memory_usage::heap_size)]
fn collected_test_modules_query<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
) -> Box<[ProgramFile<'db>]> {
    let mut modules: FxIndexSet<ProgramFile<'db>> = FxIndexSet::default();
    for root in program.search_paths(db).first_party_roots() {
        for (start, norecursedirs) in walks(db, program, root) {
            let Ok(start) = system_path_to_directory(db, &start) else {
                continue;
            };
            modules.extend(
                collected_files(db, program, start, norecursedirs)
                    .test_modules
                    .iter()
                    .copied(),
            );
        }
    }
    modules.into_iter().collect()
}

/// the `conftest.py` files of the directories a run of pytest with no path given looks in for
/// tests below the project's first-party roots (see [`walks`])
pub(super) fn collected_conftests<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
) -> &'db [ProgramFile<'db>] {
    super::project::assert_outside_home("pytest::nodes::collected_conftests");
    collected_conftests_query(db, program)
}

/// see [`collected_conftests`]
#[salsa::tracked(returns(deref), heap_size = ruff_memory_usage::heap_size)]
fn collected_conftests_query<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
) -> Box<[ProgramFile<'db>]> {
    let mut conftests: FxIndexSet<ProgramFile<'db>> = FxIndexSet::default();
    for root in program.search_paths(db).first_party_roots() {
        for (start, norecursedirs) in walks(db, program, root) {
            let Ok(start) = system_path_to_directory(db, &start) else {
                continue;
            };
            conftests.extend(
                collected_files(db, program, start, norecursedirs)
                    .conftests
                    .iter()
                    .copied(),
            );
        }
    }
    conftests.into_iter().collect()
}

/// the configurations a run may use for `module` (see [`pytest_configurations`]), `None` when it is
/// not in a directory of the system
fn module_configurations<'db>(
    db: &'db dyn Db,
    module: ProgramFile<'db>,
) -> Option<Vec<PytestConfiguration<'db>>> {
    let directory = module.file(db).path(db).as_system_path()?.parent()?;
    Some(pytest_configurations(
        db,
        directory,
        project_root(db, module.program(db), directory),
    ))
}

/// whether a run of pytest with one of `configurations` may leave `module` out: a `collect_ignore`
/// or `collect_ignore_glob` of a `conftest.py` that applies to it, or an `--ignore`,
/// `--ignore-glob` or `--deselect` in the configuration's `addopts`, may name it or a directory it
/// is in, or a `pytest_ignore_collect` hook other than pytest's own may decide. what of those
/// cannot be read may name it
fn module_may_be_left_out<'db>(
    db: &'db dyn Db,
    module: ProgramFile<'db>,
    configurations: &[PytestConfiguration<'db>],
) -> bool {
    let Some(path) = module.file(db).path(db).as_system_path() else {
        return true;
    };
    if collection_hooks_may_affect(db, module) {
        return true;
    }
    let names = |left_out: &SystemPath| path.starts_with(left_out);
    let matches_glob = |glob: &SystemPath| {
        path.ancestors()
            .any(|ancestor| fnmatch(ancestor.as_str(), glob.as_str()))
    };
    for (conftest, _) in searched_conftests(db, module).iter().copied() {
        // a `conftest.py` whose import may skip skips the directory it applies to
        if implements_hook(db, PluginScope::Module(conftest), IGNORE_HOOK)
            || module_skips(db, conftest)
        {
            return true;
        }
        let Some(directory) = conftest
            .file(db)
            .path(db)
            .as_system_path()
            .and_then(SystemPath::parent)
        else {
            return true;
        };
        for (name, as_glob) in [("collect_ignore", false), ("collect_ignore_glob", true)] {
            let Some(entries) = literal_paths(db, conftest, name) else {
                return true;
            };
            for entry in entries {
                let entry = directory.join(entry);
                if if as_glob {
                    matches_glob(&entry)
                } else {
                    names(&entry)
                } {
                    return true;
                }
            }
        }
    }
    for session in session_plugins(db, module) {
        if session.files(db).any(|plugin| {
            file_to_module(db, plugin.resolver_file(db))
                .is_none_or(|plugin| plugin.name(db).first_component() != "_pytest")
                && implements_hook(db, PluginScope::Module(plugin), IGNORE_HOOK)
        }) {
            return true;
        }
    }
    let sessions = session_plugins(db, module);
    for (index, configuration) in configurations.iter().enumerate() {
        let controls = match configuration.controls {
            ConfiguredControls::Default => continue,
            ConfiguredControls::Read(controls) => controls,
            ConfiguredControls::Unreadable => return true,
        };
        let Some(root) = configuration.directory.as_deref() else {
            continue;
        };
        let positional = given_arguments(db, sessions.get(index), &controls.positional);
        if run_may_leave_out(db, path, root, configuration, &positional) {
            return true;
        }
        let Some(left_out) = &controls.left_out else {
            return true;
        };
        for left_out in left_out {
            let leaves_out = match left_out {
                LeftOut::Path(entry) => names(&root.join(&**entry)),
                LeftOut::Glob(glob) => matches_glob(&root.join(&**glob)),
                // a node id is matched against each test's (see `may_be_deselected`)
                LeftOut::NodeId(_) => false,
            };
            if leaves_out {
                return true;
            }
        }
    }
    false
}

/// the positional arguments of `addopts` that may be paths or node ids pytest collects, each with
/// whether it certainly is one: one that follows an option pytest's own parse of `addopts` does not
/// hold is read by what the plugins of `session` declare that option takes (see
/// [`declared_options`]). a value it takes is left out, and the rest certainly are paths. when no
/// plugin declares the option so that how many values it takes can be read, the first argument
/// after it may be its value
fn given_arguments<'a>(
    db: &dyn Db,
    session: Option<&SessionPlugins<'_>>,
    positional: &'a [Positional],
) -> Vec<(&'a str, bool)> {
    positional
        .iter()
        .filter_map(|positional| {
            let Some((option, position)) = &positional.follows else {
                return Some((&*positional.argument, positional.certain));
            };
            match session.and_then(|session| option_values(db, session, option)) {
                Some(values) if values.takes(*position) => None,
                Some(_) => Some((&*positional.argument, true)),
                None => Some((&*positional.argument, positional.certain)),
            }
        })
        .collect()
}

/// how many of the arguments that follow an option `argparse` takes as its values, as the option's
/// `action` and `nargs` say
#[derive(Clone, Copy, Debug, Eq, PartialEq, get_size2::GetSize)]
enum OptionValues {
    /// this many: none for `store_true` and the like, one for `store` given no `nargs`
    Exactly(usize),
    /// `nargs="?"`, which takes the next argument when it is no option
    Optional,
    /// `nargs="*"`, `"+"` or `argparse.REMAINDER`, which take every argument up to the next option
    Every,
}

impl OptionValues {
    /// whether the option takes the argument at `position` among those that follow it
    fn takes(self, position: usize) -> bool {
        match self {
            Self::Exactly(count) => position < count,
            Self::Optional => position == 0,
            Self::Every => true,
        }
    }
}

/// how many values the option `option` takes in `session`, as the plugin that declares it says,
/// `None` when none declares it so that can be read. two plugins that declare one option have
/// pytest refuse to run, so the first declaration read is the option's
fn option_values(db: &dyn Db, session: &SessionPlugins<'_>, option: &str) -> Option<OptionValues> {
    if session.unreadable().is_some() {
        return None;
    }
    let scopes = session.groups().flatten().copied().chain(
        session
            .conftests()
            .iter()
            .map(|file| PluginScope::Module(*file)),
    );
    for scope in scopes {
        if let Some((_, values)) =
            declared_options(db, scope).find(|(declared, _)| &**declared == option)
        {
            return *values;
        }
    }
    None
}

/// the options a plugin declares in its `pytest_addoption` hook, through `addoption` or
/// `_addoption` of pytest's `Parser` or `OptionGroup` given each option string as a literal, each
/// with how many values it takes, `None` when that cannot be read
#[derive(Debug, Default, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
struct DeclaredOptions {
    options: Box<[(Box<str>, Option<OptionValues>)]>,
}

/// the hook through which a plugin declares the options of pytest's command line
const ADDOPTION_HOOK: &str = "pytest_addoption";

/// the options the plugin `scope` declares (see [`DeclaredOptions`]). a declaration in a function
/// the hook calls, or whose option strings are not literals, is not read: an option no plugin
/// declares so that it is read stays one whose values are not known
fn declared_options<'db>(
    db: &'db dyn Db,
    scope: PluginScope<'db>,
) -> impl Iterator<Item = &'db (Box<str>, Option<OptionValues>)> {
    let definitions = match scope {
        PluginScope::Module(file) => module_hook_definitions(db, file, ADDOPTION_HOOK),
        PluginScope::Class(class) => class_hook_definitions(db, class, ADDOPTION_HOOK),
    };
    definitions
        .unwrap_or_default()
        .into_iter()
        .flat_map(move |definition| function_declared_options(db, definition).options.iter())
}

/// the options the `pytest_addoption` hook the function `function` defines declares (see
/// [`declared_options`])
#[salsa::tracked(returns(ref), heap_size = ruff_memory_usage::heap_size)]
fn function_declared_options<'db>(db: &'db dyn Db, function: Definition<'db>) -> DeclaredOptions {
    struct Declarations<'db> {
        db: &'db dyn Db,
        env: ProgramEnvironment<'db>,
        typing: HookTyping<'db>,
        /// the methods of `Parser` and `OptionGroup` that declare an option
        methods: Vec<Definition<'db>>,
        /// `argparse.Action.__init__`
        action_init: Option<Definition<'db>>,
        options: Vec<(Box<str>, Option<OptionValues>)>,
    }

    impl Declarations<'_> {
        fn values(&self, call: &ast::ExprCall) -> Option<OptionValues> {
            let mut action = None;
            let mut nargs = None;
            for keyword in &call.arguments.keywords {
                match keyword.arg.as_ref().map(ast::Identifier::as_str) {
                    None => return None,
                    Some("action") => action = Some(&keyword.value),
                    Some("nargs") => nargs = Some(&keyword.value),
                    Some(_) => {}
                }
            }
            let takes_nargs = match action {
                None => true,
                Some(ast::Expr::StringLiteral(action)) => match action.value.to_str() {
                    "store" | "append" | "extend" => true,
                    "store_const" | "store_true" | "store_false" | "append_const" | "count"
                    | "help" | "version" => return Some(OptionValues::Exactly(0)),
                    _ => return None,
                },
                // an `argparse.Action` subclass that leaves `__init__` to it takes what `nargs`
                // says
                Some(action) => {
                    let Type::ClassLiteral(class) = self.typing.type_of(action) else {
                        return None;
                    };
                    let crate::place::Place::Defined(init) = Type::ClassLiteral(class)
                        .member(self.db, &self.env, "__init__")
                        .place
                    else {
                        return None;
                    };
                    self.action_init.is_some()
                        && super::callable_definition(self.db, init.ty) == self.action_init
                }
            };
            if !takes_nargs {
                return None;
            }
            match nargs {
                None => Some(OptionValues::Exactly(1)),
                Some(ast::Expr::NumberLiteral(ast::ExprNumberLiteral {
                    value: ast::Number::Int(count),
                    ..
                })) => Some(OptionValues::Exactly(count.as_usize()?)),
                Some(ast::Expr::StringLiteral(nargs)) => match nargs.value.to_str() {
                    "?" => Some(OptionValues::Optional),
                    "*" | "+" | "..." => Some(OptionValues::Every),
                    _ => None,
                },
                Some(_) => None,
            }
        }
    }

    impl<'ast> ruff_python_ast::visitor::Visitor<'ast> for Declarations<'_> {
        fn visit_stmt(&mut self, statement: &'ast ast::Stmt) {
            if matches!(
                statement,
                ast::Stmt::FunctionDef(_) | ast::Stmt::ClassDef(_)
            ) {
                return;
            }
            ruff_python_ast::visitor::walk_stmt(self, statement);
        }

        fn visit_expr(&mut self, expression: &'ast ast::Expr) {
            if let ast::Expr::Call(call) = expression
                && let Some(method) =
                    super::callable_definition(self.db, self.typing.type_of(&call.func))
                && self.methods.contains(&method)
            {
                let values = self.values(call);
                for argument in &call.arguments.args {
                    if let ast::Expr::StringLiteral(option) = argument {
                        self.options
                            .push((Box::from(option.value.to_str()), values));
                    }
                }
            }
            ruff_python_ast::visitor::walk_expr(self, expression);
        }
    }

    let _home = super::project::HomeComputation::enter("pytest::nodes::function_declared_options");
    let DefinitionKind::Function(node) = function.kind(db) else {
        return DeclaredOptions::default();
    };
    if function.file(db).is_stub(db) {
        return DeclaredOptions::default();
    }
    let file = function.program_file(db);
    let env = ProgramEnvironment::from_file(file);
    let mut methods = Vec::new();
    for class in ["Parser", "OptionGroup"] {
        let Some(class) = module_class(db, file, "_pytest.config.argparsing", class) else {
            continue;
        };
        for method in ["addoption", "_addoption"] {
            if let crate::place::Place::Defined(member) =
                Type::ClassLiteral(class).member(db, &env, method).place
                && let Some(definition) = super::callable_definition(db, member.ty)
            {
                methods.push(definition);
            }
        }
    }
    let action_init = module_class(db, file, "argparse", "Action").and_then(|action| {
        match Type::ClassLiteral(action)
            .member(db, &env, "__init__")
            .place
        {
            crate::place::Place::Defined(init) => super::callable_definition(db, init.ty),
            crate::place::Place::Undefined => None,
        }
    });
    let parsed = parsed_module(db, function.python_file(db)).load(db);
    let node = node.node(&parsed);
    let mut declarations = Declarations {
        db,
        env,
        typing: HookTyping::new(
            db,
            function,
            node,
            hook_specification(db, file, ADDOPTION_HOOK),
        ),
        methods,
        action_init,
        options: Vec::new(),
    };
    ruff_python_ast::visitor::Visitor::visit_body(&mut declarations, &node.body);
    DeclaredOptions {
        options: declarations.options.into_boxed_slice(),
    }
}

/// whether a run from `directory`, the directory of `configuration`, may not look in `module`:
/// the positional arguments of `addopts` take the place of `testpaths` (see [`run_selects`]), and
/// one that may be an option's value instead may or may not (see [`given_arguments`]). a
/// `norecursedirs` pattern may leave out a directory `module` is in below `directory`. an option
/// whose value is not read, as one an `-o` may override, may have any of the values it may
fn run_may_leave_out<'db>(
    db: &'db dyn Db,
    module: &SystemPath,
    directory: &SystemPath,
    configuration: &PytestConfiguration<'db>,
    positional: &[(&str, bool)],
) -> bool {
    let leaves_out = |paths: &[String]| run_selects(db, directory, paths, module) != Some(true);
    let certain: Vec<String> = positional
        .iter()
        .filter(|(_, certain)| *certain)
        .map(|(argument, _)| (*argument).to_string())
        .collect();
    // every set of paths the run may be given
    let mut given: Vec<Vec<String>> = Vec::new();
    if certain.is_empty() {
        // a value of an option pytest refuses as a path given would stop the run, so what may be
        // either and names no path is the option's
        for (positional, _) in positional {
            let argument = positional.split("::").next().unwrap_or(positional);
            let path = directory.join(argument);
            if system_path_to_directory(db, &path).is_ok() || system_path_to_file(db, &path).is_ok()
            {
                given.push(vec![(*positional).to_string()]);
            }
        }
        if let Some(options) = configuration.options {
            let Some(candidates) = options.testpaths.candidates(&[]) else {
                return true;
            };
            given.extend(candidates);
        }
    } else {
        given.push(certain);
    }
    if given.iter().any(|paths| leaves_out(paths)) {
        return true;
    }
    let Some(options) = configuration.options else {
        return false;
    };
    let Some(norecursedirs) = options.norecursedirs.candidates(&DEFAULT_NORECURSEDIRS) else {
        return true;
    };
    let norecursedirs: Vec<Vec<Box<str>>> = norecursedirs
        .into_iter()
        .map(|patterns| patterns.into_iter().map(Box::from).collect())
        .collect();
    // pytest leaves out a directory it walks into below a path it is given, or below `directory`
    if given.is_empty() {
        given.push(Vec::new());
    }
    for paths in &given {
        let start = paths
            .iter()
            .map(|given| directory.join(given.split("::").next().unwrap_or(given)))
            .filter(|path| !is_glob(path.as_str()) && module.starts_with(path))
            .max_by_key(|path| path.as_str().len())
            .unwrap_or_else(|| directory.to_path_buf());
        let Ok(relative) = module.strip_prefix(&start) else {
            continue;
        };
        let components: Vec<_> = relative.components().collect();
        let mut below = start.clone();
        for component in components.iter().take(components.len().saturating_sub(1)) {
            below.push(component.as_str());
            if norecursedirs
                .iter()
                .any(|patterns| is_not_recursed_into(&below, patterns))
            {
                return true;
            }
        }
    }
    false
}

/// the hook through which a plugin may have pytest leave a path out of a run
const IGNORE_HOOK: &str = "pytest_ignore_collect";

/// the hook through which a plugin may make the collector of a module in place of pytest's own
const MAKEMODULE_HOOK: &str = "pytest_pycollect_makemodule";

/// whether a hook or plugin may collect `module` in place of pytest's own collector, or change
/// what is reported of its collection, so that an error pytest's own collector would raise may not
/// be raised or reported: a collection hook that may affect the module's tests (see
/// [`collection_hooks_may_affect`]), a `pytest_pycollect_makemodule` of a `conftest.py` or plugin
/// that serves it, a `pytest_pycollect_makeitem` of a `conftest.py` that serves it or of a plugin
/// other than pytest's own, anyio's and pytest-asyncio's, which make the items pytest's own would
/// (see [`super::plugins::ItemHooks`]), or a `-p no:python`, which has pytest collect no module at
/// all. what of these is not read may
pub(super) fn collection_may_be_replaced<'db>(db: &'db dyn Db, module: ProgramFile<'db>) -> bool {
    collection_hooks_may_affect(db, module) || home_collection_may_be_replaced(db, module)
}

/// [`collection_may_be_replaced`] as a body of `module` asks it, read off the module's home alone:
/// the conftests above it and the session's plugins. the collection hooks the session's every
/// conftest and plugin may implement (see [`collection_hooks_may_affect`]) are left out: skipping,
/// deselecting or reordering items leaves every item that runs as pytest made it
pub(super) fn home_collection_may_be_replaced<'db>(
    db: &'db dyn Db,
    module: ProgramFile<'db>,
) -> bool {
    if module_hook_scopes(db, module)
        .iter()
        .any(|scope| implements_hook(db, *scope, MAKEMODULE_HOOK))
    {
        return true;
    }
    if session_plugins(db, module)
        .iter()
        .any(|session| session.item_hooks().other)
        || searched_conftests(db, module)
            .iter()
            .any(|(conftest, _)| implements_hook(db, PluginScope::Module(*conftest), ITEM_HOOK))
    {
        return true;
    }
    module_configurations(db, module).is_none_or(|configurations| {
        configurations
            .iter()
            .any(|configuration| match configuration.controls {
                ConfiguredControls::Default => false,
                ConfiguredControls::Read(controls) => controls.arguments.iter().any(
                    |argument| matches!(argument, PluginArgument::Block(name) if &**name == "python"),
                ),
                ConfiguredControls::Unreadable => true,
            })
    })
}

/// the hooks through which every plugin of the session sees the tests pytest collects, whatever
/// their path, and may mark them, deselect them or remove them (`config.hook`). a
/// `pytest_collection` that returns a value has the process it runs in leave collecting to it,
/// as pytest-xdist's has its workers collect, which changes no test
const SESSION_COLLECTION_HOOKS: [&str; 3] = [
    "pytest_collection",
    "pytest_collection_modifyitems",
    "pytest_collection_finish",
];

/// the hooks through which the plugins of a node's path see it, or the report of what it collects,
/// as it is collected (`node.ihook`)
const PATH_COLLECTION_HOOKS: [&str; 4] = [
    "pytest_collectstart",
    "pytest_make_collect_report",
    "pytest_collectreport",
    "pytest_itemcollected",
];

/// the hook whose returning a value takes the place of the report pytest would make, of what a node
/// collects
const REPORT_HOOK: &str = "pytest_make_collect_report";

/// the hook through which every plugin of the session sees its configuration before the tests
/// are collected, and may change the options that select them
const CONFIGURE_HOOK: &str = "pytest_configure";

/// whether a collection hook that sees the tests of `module` may skip or deselect them, as its body
/// may (see [`function_may_affect_items`]): one of [`PATH_COLLECTION_HOOKS`] of a `conftest.py`
/// that applies to it or of a plugin of its sessions, or one of [`SESSION_COLLECTION_HOOKS`] of any
/// `conftest.py` or plugin the session loads, pytest's own left out, or a `pytest_configure` of one
/// of those that may change the options that select tests. a plugin one of them registers while
/// pytest runs is one of them too, and one whose hooks are not read may implement any
///
/// a hook that runs as a test is set up, such as `pytest_runtest_setup`, is not read: one that may
/// call `pytest.skip` is taken as a fixture that may is (see the `unknown-fixture` rule), and the
/// test's missing fixtures are still reported. pytest-django's `pytest_collectstart` and
/// `pytest_itemcollected` are not read either: they mark only the tests of a django test class (see
/// [`DjangoTags`])
fn collection_hooks_may_affect<'db>(db: &'db dyn Db, module: ProgramFile<'db>) -> bool {
    let Some(session) = session_hook_scopes(db, module.program(db)) else {
        return true;
    };
    let Some(path) = with_registered(db, module_hook_scopes(db, module)) else {
        return true;
    };
    let django = django_plugin(db, module.program(db)).map(PluginScope::Module);
    let without_django: Vec<PluginScope<'db>> = path
        .iter()
        .copied()
        .filter(|scope| Some(*scope) != django)
        .collect();
    PATH_COLLECTION_HOOKS.iter().any(|hook| {
        let scopes = if DJANGO_TAG_HOOKS.contains(hook) {
            &without_django
        } else {
            &path
        };
        hooks_may_affect(db, scopes, hook)
    }) || SESSION_COLLECTION_HOOKS
        .iter()
        .any(|hook| hooks_may_affect(db, session, hook))
        || hooks_may_affect(db, session, CONFIGURE_HOOK)
}

/// whether a `conftest.py` of the project that a run with no path given does not load, which a
/// run that names its directory or a module below it loads, has a collection hook every plugin of
/// the session sees, through which it may change any test the run collects (see
/// [`SESSION_COLLECTION_HOOKS`] and [`hooks_may_affect`]). where the project's modules are not
/// known one may
pub(super) fn project_conftests_may_change<'db>(db: &'db dyn Db, program: Program<'db>) -> bool {
    super::project::assert_outside_home("pytest::nodes::project_conftests_may_change");
    *project_conftests_may_change_query(db, program)
}

/// see [`project_conftests_may_change`]
#[salsa::tracked(heap_size = ruff_memory_usage::heap_size)]
fn project_conftests_may_change_query<'db>(db: &'db dyn Db, program: Program<'db>) -> bool {
    let Some(modules) = super::project_index::project_modules(db, program) else {
        return true;
    };
    let loaded = collected_conftests(db, program);
    let scopes: Vec<PluginScope<'db>> = modules
        .filter(|module| {
            module
                .file(db)
                .path(db)
                .as_system_path()
                .is_some_and(|path| path.file_stem() == Some("conftest"))
                && !loaded.contains(module)
        })
        .map(PluginScope::Module)
        .collect();
    let Some(scopes) = with_registered(db, scopes) else {
        return true;
    };
    SESSION_COLLECTION_HOOKS
        .iter()
        .any(|hook| hooks_may_affect(db, &scopes, hook))
}

/// the hooks of pytest-django's plugin that give a test the marks its django test class or method
/// carries
const DJANGO_TAG_HOOKS: [&str; 2] = ["pytest_collectstart", "pytest_itemcollected"];

/// pytest-django's plugin, the module `pytest_django.plugin` as `program` resolves it
#[salsa::tracked(heap_size = ruff_memory_usage::heap_size)]
fn django_plugin<'db>(db: &'db dyn Db, program: Program<'db>) -> Option<ProgramFile<'db>> {
    let _home = super::project::HomeComputation::enter("pytest::nodes::django_plugin");
    let module = resolve_real_module_confident(
        db,
        program.resolver_environment(db),
        &KnownModule::PytestDjangoPlugin.name(),
    )
    .filter(|module| module.is_known(db, KnownModule::PytestDjangoPlugin))?;
    Some(program.program_file(db, module.file(db)?))
}

/// what pytest-django's tag hooks may do to the tests of a module
///
/// its `pytest_collectstart` gives a class's collector a mark for each of the class's `tags`, and its
/// `pytest_itemcollected` gives a test one for each of its function's, when the class derives from
/// `django.test.SimpleTestCase`. `django.test.tag` sets those tags, which are runtime data, so a test
/// of such a class may get any mark, `skip` among them. a test of the module itself is never marked
#[derive(Clone, Copy)]
enum DjangoTags<'db> {
    /// the plugin does not see the module's tests
    Absent,
    /// it does, and marks the tests of a class that may derive from this one,
    /// `django.test.SimpleTestCase`
    Marks(ClassLiteral<'db>),
    /// it does, and `django.test.SimpleTestCase` does not resolve, so the tests of any class may be
    /// marked
    AnyClass,
}

impl<'db> DjangoTags<'db> {
    /// what the tag hooks of the plugins of `module`'s path may do to its tests
    fn of(db: &'db dyn Db, module: ProgramFile<'db>) -> Self {
        let Some(plugin) = django_plugin(db, module.program(db)).filter(|plugin| {
            session_plugins(db, module)
                .iter()
                .flat_map(SessionPlugins::groups)
                .flatten()
                .any(|scope| *scope == PluginScope::Module(*plugin))
        }) else {
            return DjangoTags::Absent;
        };
        match module_class(db, plugin, "django.test", "SimpleTestCase") {
            Some(class) => DjangoTags::Marks(class),
            None => DjangoTags::AnyClass,
        }
    }

    /// whether they may mark a test collected under `node`: one of its classes may derive from
    /// `django.test.SimpleTestCase`, as one whose bases are not known may, or a class the checker
    /// cannot see is collected around the test
    fn may_mark(self, db: &'db dyn Db, node: &CollectionNode<'db>) -> bool {
        let simple_test_case = match self {
            DjangoTags::Absent => return false,
            DjangoTags::Marks(class) => class,
            DjangoTags::AnyClass => return node.open || !node.classes.is_empty(),
        };
        node.open
            || node.classes.iter().any(|class| {
                original_class_type(db, *class).is_none_or(|class| {
                    class.iter_mro(db).any(|base| match base {
                        ClassBase::Class(base) => base.class_literal(db) == simple_test_case,
                        ClassBase::Any | ClassBase::Dynamic(_) | ClassBase::Divergent(_) => true,
                        ClassBase::Protocol | ClassBase::Generic | ClassBase::TypedDict(_) => false,
                    })
                })
            })
    }
}

/// `scopes` with the plugins the modules among them register while pytest runs (see
/// [`runtime_registrations`]), `None` when one of those is not read
pub(super) fn with_registered<'db>(
    db: &'db dyn Db,
    mut scopes: Vec<PluginScope<'db>>,
) -> Option<Vec<PluginScope<'db>>> {
    let mut index = 0;
    while let Some(scope) = scopes.get(index).copied() {
        index += 1;
        let PluginScope::Module(file) = scope else {
            continue;
        };
        let registrations = runtime_registrations(db, file);
        if registrations.unreadable {
            return None;
        }
        for class in &registrations.classes {
            let class = PluginScope::Class(*class);
            if !scopes.contains(&class) {
                scopes.push(class);
            }
        }
    }
    Some(scopes)
}

/// the `conftest.py` files that apply to `module` and the plugins of its sessions, pytest's own
/// left out
pub(super) fn module_hook_scopes<'db>(
    db: &'db dyn Db,
    module: ProgramFile<'db>,
) -> Vec<PluginScope<'db>> {
    let mut scopes: Vec<PluginScope<'db>> = searched_conftests(db, module)
        .iter()
        .map(|(conftest, _)| PluginScope::Module(*conftest))
        .collect();
    for scope in session_plugins(db, module)
        .iter()
        .flat_map(SessionPlugins::groups)
        .flatten()
    {
        let is_pytests_own = match scope {
            PluginScope::Module(file) => file_to_module(db, file.resolver_file(db))
                .is_some_and(|plugin| plugin.name(db).first_component() == "_pytest"),
            PluginScope::Class(_) => false,
        };
        if !is_pytests_own && !scopes.contains(scope) {
            scopes.push(*scope);
        }
    }
    scopes
}

/// the `conftest.py` files and plugins a session that collects the project's tests loads, with
/// those they register while pytest runs (see [`module_hook_scopes`] and [`with_registered`]),
/// `None` when one of those is not read
fn session_hook_scopes<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
) -> Option<&'db [PluginScope<'db>]> {
    super::project::assert_outside_home("pytest::nodes::session_hook_scopes");
    session_hook_scopes_query(db, program)
}

/// see [`session_hook_scopes`]
#[salsa::tracked(returns(as_deref), heap_size = ruff_memory_usage::heap_size)]
fn session_hook_scopes_query<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
) -> Option<Box<[PluginScope<'db>]>> {
    let mut scopes: FxIndexSet<PluginScope<'db>> = FxIndexSet::default();
    for module in collected_test_modules(db, program) {
        scopes.extend(module_hook_scopes(db, *module));
    }
    Some(with_registered(db, scopes.into_iter().collect())?.into_boxed_slice())
}

/// whether the hook `hook` one of `scopes` implements may skip, deselect or remove the tests it
/// sees: a body that may, or a binding of it that is not read. a `pytest_configure` may when it
/// may change the options that select tests (see [`function_may_change_options`]), and a
/// `pytest_make_collect_report` when it may return a report in place of pytest's
fn hooks_may_affect<'db>(db: &'db dyn Db, scopes: &[PluginScope<'db>], hook: &str) -> bool {
    scopes.iter().any(|scope| {
        if !implements_hook(db, *scope, hook) {
            return false;
        }
        let (definitions, spec) = match *scope {
            // what the module binds to the hook's name once it has run, as at runtime
            PluginScope::Module(file) => (
                module_hook_definitions(db, file, hook),
                hook_specification(db, file, hook),
            ),
            PluginScope::Class(class) => (
                class_hook_definitions(db, class, hook),
                hook_specification(db, class.program_file(db), hook),
            ),
        };
        let Some(definitions) = definitions else {
            return true;
        };
        // a hook imported from another module is what that module binds
        let mut visited = FxHashSet::default();
        let mut followed = Vec::new();
        for definition in definitions {
            for value in definition_values(db, definition, &mut visited) {
                match value {
                    Resolved::Definition(definition) => followed.push(definition),
                    Resolved::Module(..) => return true,
                }
            }
        }
        followed.iter().any(|definition| {
            if is_known_keeping_hook(db, *definition, hook) {
                return false;
            }
            !matches!(definition.kind(db), DefinitionKind::Function(_))
                || !hook_decorators_keep_function(db, *definition)
                || if hook == CONFIGURE_HOOK {
                    function_may_change_options(db, *definition, spec)
                } else {
                    function_may_affect_items(db, *definition, spec)
                        || (hook == REPORT_HOOK && function_may_return_value(db, *definition))
                }
        })
    })
}

/// the collection hooks of well-known plugins that keep every test they see and give none a mark,
/// by the module that defines them, which are not read
///
/// anyio's `pytest_collection_finish` replaces an `anyio`-marked coroutine test with a copy for
/// each backend, which requests the test's fixtures and `anyio_backend`, which anyio provides.
/// pytest-randomly's `pytest_collection_modifyitems` shuffles the tests. the report pytest-html
/// registers keeps the failed collection reports it sees, and counts the tests
const KNOWN_KEEPING_HOOKS: [(KnownModule, &str); 4] = [
    (KnownModule::AnyioPytestPlugin, "pytest_collection_finish"),
    (KnownModule::PytestRandomly, "pytest_collection_modifyitems"),
    (KnownModule::PytestHtmlBaseReport, "pytest_collectreport"),
    (
        KnownModule::PytestHtmlBaseReport,
        "pytest_collection_finish",
    ),
];

/// whether `definition` is one of [`KNOWN_KEEPING_HOOKS`], the hook `hook`
fn is_known_keeping_hook<'db>(db: &'db dyn Db, definition: Definition<'db>, hook: &str) -> bool {
    let Some(module) = file_to_module(db, definition.program_file(db).resolver_file(db)) else {
        return false;
    };
    KNOWN_KEEPING_HOOKS
        .iter()
        .any(|(known, name)| *name == hook && module.is_known(db, *known))
}

/// the definitions of the method `hook` an instance of `class` finds, the first its hierarchy
/// binds, `None` when a base that is not statically known may bind it
pub(super) fn class_hook_definitions<'db>(
    db: &'db dyn Db,
    class: ClassLiteral<'db>,
    hook: &str,
) -> Option<Vec<Definition<'db>>> {
    for base in class.iter_mro(db) {
        let base = match base {
            ClassBase::Class(base) if base.is_object(db) => continue,
            ClassBase::Class(base) => base,
            ClassBase::Protocol | ClassBase::Generic | ClassBase::TypedDict(_) => continue,
            ClassBase::Any | ClassBase::Dynamic(_) | ClassBase::Divergent(_) => return None,
        };
        let (base, _) = base.static_class_literal_and_specialization(db)?;
        let body = base.body_scope(db);
        let table = place_table(db, body);
        let Some(symbol) = table
            .symbol_id(hook)
            .filter(|symbol| table.symbol(*symbol).is_bound())
        else {
            continue;
        };
        let mut definitions = Vec::new();
        for binding in use_def_map(db, body).end_of_scope_symbol_bindings(symbol) {
            match binding.binding {
                ty_python_core::definition::DefinitionState::Defined(definition) => {
                    definitions.push(definition);
                }
                _ => return None,
            }
        }
        return Some(definitions);
    }
    Some(Vec::new())
}

/// whether the function `function` defines may return a value other than `None`: a `return` of
/// one, or a body with no source to read
fn function_may_return_value<'db>(db: &'db dyn Db, function: Definition<'db>) -> bool {
    let DefinitionKind::Function(node) = function.kind(db) else {
        return true;
    };
    if function.file(db).is_stub(db) {
        return true;
    }
    let parsed = parsed_module(db, function.python_file(db)).load(db);
    let mut returned = Vec::new();
    ruff_python_ast::statement_visitor::StatementVisitor::visit_body(
        &mut super::ReturnedValues {
            values: &mut returned,
        },
        &node.node(&parsed).body,
    );
    returned
        .iter()
        .any(|value| !crate::types::definition_expression_type(db, function, value).is_none(db))
}

/// the options pytest's own collection and selection read once `pytest_configure` has run, by the
/// names `argparse` stores them under (`_pytest.main`, `_pytest.mark`, `_pytest.python`,
/// `_pytest.stepwise` and `_pytest.cacheprovider`), with pytest-asyncio's mode, which its model
/// reads (see [`super::plugins::AwaitedFixtures`])
const SELECTION_OPTIONS: [&str; 18] = [
    "markexpr",
    "keyword",
    "deselect",
    "ignore",
    "ignore_glob",
    "collect_in_virtualenv",
    "collectonly",
    "keepduplicates",
    "pyargs",
    "importmode",
    "file_or_dir",
    "stepwise",
    "stepwise_skip",
    "stepwise_reset",
    "lf",
    "failedfirst",
    "last_failed_no_failures",
    "asyncio_mode",
];

/// whether calling the `pytest_configure` the function `function` defines may change the options
/// that select tests: its body writes one of [`SELECTION_OPTIONS`] of an `argparse` namespace, as
/// `config.option.markexpr = ...` does, or an attribute pytest's `Config` has, such as `option`
/// itself, or one of either whose name is not a literal through `setattr` or `delattr`, or hands
/// one to `vars`, or calls a function of the project whose body may. an attribute `Config` does not
/// have, such as `config._started`, and an option a plugin adds, which pytest's own selection does
/// not read, change nothing: a hook that reads one is read itself. a function with no source to
/// read may. the hook's parameters hold what its specification, `spec`, says
#[salsa::tracked(
    returns(copy),
    cycle_initial = |_, _, _, _, _| false,
    heap_size = ruff_memory_usage::heap_size,
)]
fn function_may_change_options<'db>(
    db: &'db dyn Db,
    function: Definition<'db>,
    spec: Option<Definition<'db>>,
) -> bool {
    /// what an expression may hold, of what holds the options
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Holder {
        /// neither
        Neither,
        /// pytest's `Config`
        Config,
        /// an `argparse` namespace, as `config.option` is
        Namespace,
    }

    struct Writes<'db> {
        db: &'db dyn Db,
        env: ProgramEnvironment<'db>,
        typing: HookTyping<'db>,
        /// the scope of the function's body
        scope: ScopeId<'db>,
        /// pytest's `Config`
        config: Option<ClassLiteral<'db>>,
        /// `argparse`'s `Namespace`
        namespace: Option<ClassLiteral<'db>>,
        may: bool,
    }

    impl Writes<'_> {
        fn holder(&self, expression: &ast::Expr) -> Holder {
            let ty = self.typing.type_of(expression);
            let Some(class) = ty.nominal_class(self.db, &self.env) else {
                return Holder::Neither;
            };
            for base in class.iter_mro(self.db).filter_map(ClassBase::into_class) {
                let base = Some(base.class_literal(self.db));
                if base == self.config {
                    return Holder::Config;
                }
                if base == self.namespace {
                    return Holder::Namespace;
                }
            }
            Holder::Neither
        }

        /// whether writing the attribute `name` of what `holder` holds may change the options that
        /// select tests, `None` for a name that is not known
        fn writes_attribute(&self, holder: Holder, name: Option<&str>) -> bool {
            match (holder, name) {
                (Holder::Neither, _) => false,
                (_, None) => true,
                (Holder::Namespace, Some(name)) => SELECTION_OPTIONS.contains(&name),
                (Holder::Config, Some(name)) => self.config.is_some_and(|config| {
                    matches!(
                        config
                            .to_non_generic_instance(self.db, &self.env)
                            .member(self.db, &self.env, name)
                            .place,
                        crate::place::Place::Defined(_)
                    )
                }),
            }
        }

        fn writes_options(&self, target: &ast::Expr) -> bool {
            match target {
                ast::Expr::Attribute(attribute) => self
                    .writes_attribute(self.holder(&attribute.value), Some(attribute.attr.as_str())),
                ast::Expr::Subscript(subscript) => self.holder(&subscript.value) != Holder::Neither,
                ast::Expr::Tuple(ast::ExprTuple { elts, .. })
                | ast::Expr::List(ast::ExprList { elts, .. }) => {
                    elts.iter().any(|element| self.writes_options(element))
                }
                ast::Expr::Starred(starred) => self.writes_options(&starred.value),
                _ => false,
            }
        }
    }

    impl<'ast> ruff_python_ast::visitor::Visitor<'ast> for Writes<'_> {
        fn visit_stmt(&mut self, statement: &'ast ast::Stmt) {
            if self.may {
                return;
            }
            let written: Vec<&ast::Expr> = match statement {
                ast::Stmt::FunctionDef(_) | ast::Stmt::ClassDef(_) => return,
                ast::Stmt::Assign(assign) => assign.targets.iter().collect(),
                ast::Stmt::AnnAssign(assign) => vec![&*assign.target],
                ast::Stmt::AugAssign(assign) => vec![&*assign.target],
                ast::Stmt::Delete(delete) => delete.targets.iter().collect(),
                _ => Vec::new(),
            };
            if written.iter().any(|target| self.writes_options(target)) {
                self.may = true;
                return;
            }
            ruff_python_ast::visitor::walk_stmt(self, statement);
        }

        fn visit_expr(&mut self, expression: &'ast ast::Expr) {
            if self.may {
                return;
            }
            if let ast::Expr::Call(call) = expression {
                let first = call.arguments.args.first();
                // what is called is read through what the names it is spelled with resolve to,
                // which types nothing, a name bound nowhere being a builtin
                let mut visited = FxHashSet::default();
                let callees = resolved_values(self.db, self.scope, &call.func, &mut visited);
                let may = if callees.is_empty()
                    && let ast::Expr::Name(name) = call.func.as_ref()
                    && super::marks::statically_reaching_definitions(self.db, self.scope, name)
                        .is_empty()
                    && let Some(first) = first
                {
                    let holder = self.holder(first);
                    match name.id.as_str() {
                        "setattr" | "delattr" => {
                            let attribute = match call.arguments.args.get(1) {
                                Some(ast::Expr::StringLiteral(literal)) => {
                                    Some(literal.value.to_str())
                                }
                                _ => None,
                            };
                            self.writes_attribute(holder, attribute)
                        }
                        "vars" => holder != Holder::Neither,
                        _ => false,
                    }
                } else {
                    callees.into_iter().any(|callee| match callee {
                        Resolved::Definition(callee) => {
                            matches!(callee.kind(self.db), DefinitionKind::Function(_))
                                && !super::is_standard_library(
                                    self.db,
                                    callee.program_file(self.db),
                                )
                                && function_may_change_options(self.db, callee, None)
                        }
                        Resolved::Module(..) => false,
                    })
                };
                if may {
                    self.may = true;
                    return;
                }
            }
            ruff_python_ast::visitor::walk_expr(self, expression);
        }
    }

    let _home =
        super::project::HomeComputation::enter("pytest::nodes::function_may_change_options");
    let DefinitionKind::Function(node) = function.kind(db) else {
        return true;
    };
    if function.file(db).is_stub(db) {
        return true;
    }
    let file = function.program_file(db);
    let class_of = |module: &str, name: &str| {
        module_global_definitions(db, file, module, name)
            .into_iter()
            .find_map(|definition| match binding_type(db, definition) {
                Type::ClassLiteral(class) => Some(class),
                _ => None,
            })
    };
    let config = class_of("_pytest.config", "Config");
    let namespace = class_of("argparse", "Namespace");
    let parsed = parsed_module(db, function.python_file(db)).load(db);
    let node = node.node(&parsed);
    let mut writes = Writes {
        db,
        env: ProgramEnvironment::from_file(file),
        typing: HookTyping::new(db, function, node, spec),
        scope: semantic_index(db, file)
            .node_scope(NodeWithScopeRef::Function(node))
            .to_scope_id(db, file),
        config,
        namespace,
        may: false,
    };
    ruff_python_ast::visitor::Visitor::visit_body(&mut writes, &node.body);
    writes.may
}

/// the plugins a module registers while pytest runs, through a `register` of pluggy's
/// `PluginManager`, as `config.pluginmanager.register(Plugin())` in a `pytest_configure` does
#[derive(Debug, Default, Clone, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
struct RuntimeRegistrations<'db> {
    /// the classes of the plugins registered, a class itself or an instance of one
    classes: Box<[ClassLiteral<'db>]>,
    /// whether one registered is neither, and so has hooks that are not read
    unreadable: bool,
}

impl<'db> RuntimeRegistrations<'db> {
    fn add_class(&mut self, class: ClassLiteral<'db>) {
        if !self.classes.contains(&class) {
            let mut classes = std::mem::take(&mut self.classes).into_vec();
            classes.push(class);
            self.classes = classes.into_boxed_slice();
        }
    }

    fn add(&mut self, other: &Self) {
        self.unreadable |= other.unreadable;
        for class in &other.classes {
            self.add_class(*class);
        }
    }
}

/// the plugins `file` registers while pytest runs (see [`RuntimeRegistrations`]): those the hooks it
/// binds at module level register when pytest calls them, a function a `hookimpl(specname=...)`
/// decorator registers under a hook among them (see [`function_registrations`])
#[salsa::tracked(returns(ref), heap_size = ruff_memory_usage::heap_size)]
fn runtime_registrations<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
) -> RuntimeRegistrations<'db> {
    let _home = super::project::HomeComputation::enter("pytest::nodes::runtime_registrations");
    let mut found = RuntimeRegistrations::default();
    let importing = ImportingFile::File(file.file(db), file.resolver_environment(db));
    let Some(hookspec) = ModuleName::new_static("_pytest.hookspec")
        .and_then(|module| resolve_module(db, importing, &module))
        .and_then(|module| module.file(db))
    else {
        return found;
    };
    let hookspec = ProgramFile::new(db, hookspec, file.program(db));
    let scope = global_scope(db, file);
    let table = place_table(db, scope);
    let mut hooks: Vec<Definition<'db>> = specnamed_hooks(db, file).implementing_any().collect();
    for (symbol, bindings) in use_def_map(db, scope).all_end_of_scope_symbol_bindings() {
        let name = table.symbol(symbol).name();
        if !binds_symbol(db, hookspec, name) {
            continue;
        }
        for binding in bindings {
            if let ty_python_core::definition::DefinitionState::Defined(definition) =
                binding.binding
                && !hooks.contains(&definition)
            {
                hooks.push(definition);
            }
        }
    }
    for hook in hooks {
        let spec = hook
            .place(db)
            .as_symbol()
            .and_then(|symbol| hook_specification(db, file, table.symbol(symbol).name()));
        found.add(function_registrations(db, hook, spec));
    }
    found
}

/// the class of the object `expression`, written in `scope`, makes, read through what the names it
/// is spelled with resolve to, which types nothing: a call of a class, or a name bound only to one
fn constructed_class<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
    expression: &ast::Expr,
) -> Option<ClassLiteral<'db>> {
    let ast::Expr::Call(call) = expression else {
        let ast::Expr::Name(name) = expression else {
            return None;
        };
        let parsed = parsed_module(db, scope.program_file(db).python_file(db)).load(db);
        let mut found = None;
        for definition in super::marks::statically_reaching_definitions(db, scope, name) {
            let DefinitionKind::Assignment(assignment) = definition.kind(db) else {
                return None;
            };
            let class = constructed_class(db, definition.scope(db), assignment.value(&parsed))?;
            if found.is_some_and(|found| found != class) {
                return None;
            }
            found = Some(class);
        }
        return found;
    };
    let mut visited = FxHashSet::default();
    let mut found = None;
    for value in resolved_values(db, scope, &call.func, &mut visited) {
        let Resolved::Definition(definition) = value else {
            return None;
        };
        let Type::ClassLiteral(class) = binding_type(db, definition) else {
            return None;
        };
        if found.is_some_and(|found| found != class) {
            return None;
        }
        found = Some(class);
    }
    found
}

/// the plugins calling the function `function` defines registers (see [`RuntimeRegistrations`]):
/// read off the calls in its body of a method named `register` whose receiver may be a
/// `PluginManager` of pluggy's, and of the functions it calls in turn, found through what the
/// names they are spelled with resolve to. the hook's parameters hold what its specification,
/// `spec`, says
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _, _| RuntimeRegistrations::default(),
    heap_size = ruff_memory_usage::heap_size,
)]
fn function_registrations<'db>(
    db: &'db dyn Db,
    function: Definition<'db>,
    spec: Option<Definition<'db>>,
) -> RuntimeRegistrations<'db> {
    struct Calls<'db, 'n> {
        db: &'db dyn Db,
        env: ProgramEnvironment<'db>,
        manager: ClassLiteral<'db>,
        function: Definition<'db>,
        node: &'n ast::StmtFunctionDef,
        spec: Option<Definition<'db>>,
        /// made when an expression is first typed
        typing: Option<HookTyping<'db>>,
        /// the scope of the function's body
        scope: ScopeId<'db>,
        found: RuntimeRegistrations<'db>,
    }

    impl<'db> Calls<'db, '_> {
        /// registers a plugin of the type `plugin`: a class, or an instance of one
        fn add_plugin(&mut self, plugin: Type<'db>) {
            match plugin {
                Type::ClassLiteral(class) => self.found.add_class(class),
                plugin if !plugin.is_dynamic() => match plugin.nominal_class(self.db, &self.env) {
                    Some(class) => self.found.add_class(class.class_literal(self.db)),
                    None => self.found.unreadable = true,
                },
                _ => self.found.unreadable = true,
            }
        }

        fn type_of(&mut self, expression: &ast::Expr) -> Type<'db> {
            let (db, function, node, spec) = (self.db, self.function, self.node, self.spec);
            self.typing
                .get_or_insert_with(|| HookTyping::new(db, function, node, spec))
                .type_of(expression)
        }
    }

    impl<'a> ruff_python_ast::visitor::Visitor<'a> for Calls<'_, '_> {
        fn visit_stmt(&mut self, statement: &'a ast::Stmt) {
            // a function it defines runs where it is called
            if matches!(
                statement,
                ast::Stmt::FunctionDef(_) | ast::Stmt::ClassDef(_)
            ) {
                return;
            }
            ruff_python_ast::visitor::walk_stmt(self, statement);
        }

        fn visit_expr(&mut self, expression: &'a ast::Expr) {
            if let ast::Expr::Call(call) = expression {
                if let ast::Expr::Attribute(method) = call.func.as_ref()
                    && method.attr.as_str() == "register"
                {
                    let receiver = self.type_of(&method.value);
                    if is_instance_of(self.db, &self.env, receiver, self.manager)
                        || receiver.is_dynamic()
                    {
                        let structural = call
                            .arguments
                            .args
                            .first()
                            .and_then(|plugin| constructed_class(self.db, self.scope, plugin));
                        if let Some(class) = structural {
                            self.found.add_class(class);
                            ruff_python_ast::visitor::walk_expr(self, expression);
                            return;
                        }
                        match call
                            .arguments
                            .args
                            .first()
                            .map(|plugin| self.type_of(plugin))
                        {
                            // a union registers one of its members
                            Some(Type::Union(union)) => {
                                for plugin in union.elements(self.db) {
                                    self.add_plugin(*plugin);
                                }
                            }
                            Some(plugin) => self.add_plugin(plugin),
                            None => self.found.unreadable = true,
                        }
                    }
                } else {
                    // the functions it calls are read through what their names resolve to, which
                    // types nothing
                    let mut visited = FxHashSet::default();
                    for value in resolved_values(self.db, self.scope, &call.func, &mut visited) {
                        if let Resolved::Definition(callee) = value
                            && matches!(callee.kind(self.db), DefinitionKind::Function(_))
                            && !super::is_standard_library(self.db, callee.program_file(self.db))
                        {
                            let registered = function_registrations(self.db, callee, None);
                            self.found.add(registered);
                        }
                    }
                }
            }
            ruff_python_ast::visitor::walk_expr(self, expression);
        }
    }

    let _home = super::project::HomeComputation::enter("pytest::nodes::function_registrations");
    let DefinitionKind::Function(node) = function.kind(db) else {
        return RuntimeRegistrations::default();
    };
    let file = function.program_file(db);
    if function.file(db).is_stub(db) {
        return RuntimeRegistrations::default();
    }
    let Some(manager) = pluggy_class(db, file, "PluginManager") else {
        return RuntimeRegistrations::default();
    };
    let module = parsed_module(db, function.python_file(db)).load(db);
    let node = node.node(&module);
    let mut calls = Calls {
        db,
        env: ProgramEnvironment::from_file(file),
        manager,
        function,
        node,
        spec,
        typing: None,
        scope: semantic_index(db, file)
            .node_scope(NodeWithScopeRef::Function(node))
            .to_scope_id(db, file),
        found: RuntimeRegistrations::default(),
    };
    ruff_python_ast::visitor::Visitor::visit_body(&mut calls, &node.body);
    calls.found
}

/// whether the decorators of the function `definition` defines leave the function itself bound:
/// each is a `pytest.hookimpl` marker, or a function that returns what it is given
fn hook_decorators_keep_function<'db>(db: &'db dyn Db, definition: Definition<'db>) -> bool {
    let DefinitionKind::Function(function) = definition.kind(db) else {
        return false;
    };
    let module = parsed_module(db, definition.python_file(db)).load(db);
    let env = ProgramEnvironment::from_file(definition.program_file(db));
    function
        .node(&module)
        .decorator_list
        .iter()
        .all(|decorator| {
            let marker = match &decorator.expression {
                ast::Expr::Call(call) => &call.func,
                expression => expression,
            };
            is_hookimpl_marker(
                db,
                &env,
                definition,
                super::decorator_expression_type(db, definition, marker),
            ) || super::decorator_functions(db, definition, &decorator.expression, 0).is_some_and(
                |functions| {
                    !functions.is_empty()
                        && functions
                            .iter()
                            .all(|function| super::returns_first_parameter(db, *function))
                },
            )
        })
}

/// whether calling the function `function` defines may skip, deselect or remove the tests a
/// collection hook sees, or mark them: its body writes to an attribute or an item of anything, such
/// as `items[:] = ...` or `item.keywords[...] = ...`, calls a function whose body may, or makes a
/// call that cannot be read
///
/// what a call does is read off what it calls: a function of the project or of an installed
/// package is read by its body in turn, as is one handed to the standard library to call, such as
/// a sort's key. a function of the standard library changes nothing unless it is given what holds
/// the tests: one of the parameters, a name that comes to hold one, or a `list`. sorting or
/// shuffling the tests in place, `items.sort(key=...)`, `items.reverse()`, `random.shuffle(items)`
/// and `items[:] = sorted(items, ...)`, keeps every test, and so do the builtins that only read
/// what they are given. a function of the standard library a stub alone declares is read as
/// described; any other function with no source to read may do anything
///
/// a hook's parameters pytest fills by the hook's specification, `spec`, whose annotations give
/// what one the hook leaves unannotated holds: `items` is a `list` of the tests
#[salsa::tracked(
    returns(copy),
    cycle_initial = |_, _, _, _, _| false,
    heap_size = ruff_memory_usage::heap_size,
)]
fn function_may_affect_items<'db>(
    db: &'db dyn Db,
    function: Definition<'db>,
    spec: Option<Definition<'db>>,
) -> bool {
    let _home = super::project::HomeComputation::enter("pytest::nodes::function_may_affect_items");
    let DefinitionKind::Function(node) = function.kind(db) else {
        return true;
    };
    if function.file(db).is_stub(db) {
        return true;
    }
    let parsed = parsed_module(db, function.python_file(db)).load(db);
    let node = node.node(&parsed);
    let env = ProgramEnvironment::from_file(function.program_file(db));
    let typing = HookTyping::new(db, function, node, spec);
    let mut effects = Effects {
        db,
        env,
        typing,
        held: node
            .parameters
            .iter()
            .map(|parameter| parameter.name().id.clone())
            .collect(),
        may: false,
    };
    // its decorators ran when it was defined, before any test was collected
    ruff_python_ast::visitor::Visitor::visit_body(&mut effects, &node.body);
    effects.may
}

/// the function pytest's `_pytest.hookspec` specifies the hook `hook` by, as the session of `file`
/// resolves it
pub(super) fn hook_specification<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    hook: &str,
) -> Option<Definition<'db>> {
    let importing = ImportingFile::File(file.file(db), file.resolver_environment(db));
    let module = resolve_module(db, importing, &ModuleName::new_static("_pytest.hookspec")?)?;
    let module = ProgramFile::new(db, module.file(db)?, file.program(db));
    let resolution = crate::place::definitions::definitions_for_module_global(db, module, hook)?;
    resolution
        .definitions()
        .iter()
        .copied()
        .find(|definition| matches!(definition.kind(db), DefinitionKind::Function(_)))
}

/// the types the annotations of the hook specification `spec` give its parameters, by name
pub(super) fn specified_parameter_types<'db>(
    db: &'db dyn Db,
    spec: Definition<'db>,
) -> Vec<(Name, Type<'db>)> {
    let Type::FunctionLiteral(function) = binding_type(db, spec) else {
        return Vec::new();
    };
    let signature = function.signature(db);
    let Some(signature) = signature.iter().last() else {
        return Vec::new();
    };
    signature
        .parameters()
        .iter()
        .filter_map(|parameter| Some((parameter.name()?.clone(), parameter.annotated_type())))
        .collect()
}

/// types the expressions of a hook's body, where an unannotated parameter the body never binds
/// again holds what the hook's specification says
pub(super) struct HookTyping<'db> {
    db: &'db dyn Db,
    env: ProgramEnvironment<'db>,
    function: Definition<'db>,
    /// what the hook specification says the parameters hold, by name
    parameter_types: Vec<(Name, Type<'db>)>,
    /// the scope of the function's body
    body: ScopeId<'db>,
}

impl<'db> HookTyping<'db> {
    /// the typing of the body of `node`, the function `function` defines, a hook specified by
    /// `spec`
    pub(super) fn new(
        db: &'db dyn Db,
        function: Definition<'db>,
        node: &ast::StmtFunctionDef,
        spec: Option<Definition<'db>>,
    ) -> Self {
        // a parameter the body binds again holds what it is bound to
        let body = semantic_index(db, function.program_file(db))
            .node_scope(NodeWithScopeRef::Function(node))
            .to_scope_id(db, function.program_file(db));
        let table = place_table(db, body);
        let bindings_of = |name: &Name| {
            table.symbol_id(name).map_or(0, |symbol| {
                use_def_map(db, body)
                    .definitions_with_usage()
                    .filter(|(_, definition, _)| definition.place(db).as_symbol() == Some(symbol))
                    .count()
            })
        };
        let parameter_types = spec
            .map(|spec| specified_parameter_types(db, spec))
            .unwrap_or_default()
            .into_iter()
            .filter(|(name, _)| {
                node.parameters.iter().any(|parameter| {
                    parameter.name().id == *name && parameter.annotation().is_none()
                }) && bindings_of(name) == 1
            })
            .collect();
        Self {
            db,
            env: ProgramEnvironment::from_file(function.program_file(db)),
            function,
            parameter_types,
            body,
        }
    }

    /// the type of `expression`, where an unannotated parameter of a hook holds what the hook's
    /// specification says
    pub(super) fn type_of(&self, expression: &ast::Expr) -> Type<'db> {
        self.specified_type(expression).unwrap_or_else(|| {
            crate::types::definition_expression_type(self.db, self.function, expression)
        })
    }

    /// what the hook specification says `expression` holds: an unannotated parameter the body
    /// never binds again, an attribute of one, what a method of one returns, or a name the body
    /// binds once, to one of those
    fn specified_type(&self, expression: &ast::Expr) -> Option<Type<'db>> {
        match expression {
            ast::Expr::Name(name) => {
                if let Some((_, specified)) = self
                    .parameter_types
                    .iter()
                    .find(|(parameter, _)| *parameter == name.id)
                {
                    return Some(*specified);
                }
                if self.parameter_types.is_empty() {
                    return None;
                }
                let [definition] =
                    super::marks::statically_reaching_definitions(self.db, self.body, name)[..]
                else {
                    return None;
                };
                let DefinitionKind::Assignment(assignment) = definition.kind(self.db) else {
                    return None;
                };
                let parsed =
                    parsed_module(self.db, self.function.python_file(self.db)).load(self.db);
                if !matches!(assignment.target(&parsed), ast::Expr::Name(_))
                    || definition.scope(self.db) != self.body
                {
                    return None;
                }
                self.specified_type(assignment.value(&parsed))
            }
            ast::Expr::Attribute(attribute) => {
                let value = self.specified_type(&attribute.value)?;
                match value.member(self.db, &self.env, attribute.attr.id()).place {
                    crate::place::Place::Defined(place) => Some(place.ty),
                    crate::place::Place::Undefined => None,
                }
            }
            ast::Expr::Call(call) if matches!(*call.func, ast::Expr::Attribute(_)) => {
                let Type::BoundMethod(method) = self.specified_type(&call.func)? else {
                    return None;
                };
                let signatures = method.bound_signatures(self.db)?;
                let mut signatures = signatures.iter();
                let signature = signatures.next()?;
                signatures.next().is_none().then_some(signature.return_ty)
            }
            _ => None,
        }
    }
}

/// reads a function body for [`function_may_affect_items`]
struct Effects<'db> {
    db: &'db dyn Db,
    env: ProgramEnvironment<'db>,
    typing: HookTyping<'db>,
    /// the names that may hold what the function is given: its parameters, and the names bound to
    /// what reads one
    held: Vec<Name>,
    may: bool,
}

impl<'db> Effects<'db> {
    fn type_of(&self, expression: &ast::Expr) -> Type<'db> {
        self.typing.type_of(expression)
    }

    /// whether `expression` reads a name that may hold what the function is given
    fn mentions_held(&self, expression: &ast::Expr) -> bool {
        struct Mentions<'a> {
            held: &'a [Name],
            found: bool,
        }
        impl<'ast> ruff_python_ast::visitor::Visitor<'ast> for Mentions<'_> {
            fn visit_expr(&mut self, expression: &'ast ast::Expr) {
                if let ast::Expr::Name(name) = expression
                    && self.held.contains(&name.id)
                {
                    self.found = true;
                }
                ruff_python_ast::visitor::walk_expr(self, expression);
            }
        }
        let mut mentions = Mentions {
            held: &self.held,
            found: false,
        };
        ruff_python_ast::visitor::Visitor::visit_expr(&mut mentions, expression);
        mentions.found
    }

    fn hold(&mut self, target: &ast::Expr) {
        match target {
            ast::Expr::Name(name) => {
                if !self.held.contains(&name.id) {
                    self.held.push(name.id.clone());
                }
            }
            ast::Expr::Tuple(ast::ExprTuple { elts, .. })
            | ast::Expr::List(ast::ExprList { elts, .. }) => {
                for element in elts {
                    self.hold(element);
                }
            }
            ast::Expr::Starred(starred) => self.hold(&starred.value),
            _ => {}
        }
    }

    /// whether calling `callee` may: a function with a body to read whose body may
    fn callee_may(&self, callee: Type<'db>) -> bool {
        let function = match callee {
            Type::FunctionLiteral(function) => function.definition(self.db),
            Type::BoundMethod(method) => match method.function(self.db) {
                Some(function) => function.definition(self.db),
                None => return true,
            },
            _ => return true,
        };
        function_may_affect_items(self.db, function, None)
    }

    /// whether `callee`, of the standard library, only reads what it is given or keeps every test
    /// it is handed, resolved by the symbol it is
    fn keeps_tests(&self, callee: Type<'db>) -> bool {
        let (db, env) = (self.db, &self.env);
        super::is_list_method(db, env, callee, "sort")
            || super::is_list_method(db, env, callee, "reverse")
            || super::is_known_module_symbol(db, env, callee, KnownModule::Random, "shuffle")
            || [
                "sorted",
                "reversed",
                "next",
                "len",
                "isinstance",
                "issubclass",
                "getattr",
                "hasattr",
            ]
            .iter()
            .any(|name| super::is_known_module_symbol(db, env, callee, KnownModule::Builtins, name))
    }

    /// whether `expression`, handed to a function of the standard library, may be what holds the
    /// tests
    fn may_hold_tests(&self, expression: &ast::Expr) -> bool {
        let reads_held = match expression {
            ast::Expr::Name(_) | ast::Expr::Attribute(_) | ast::Expr::Subscript(_) => {
                self.mentions_held(expression)
            }
            ast::Expr::Starred(starred) => return self.may_hold_tests(&starred.value),
            _ => false,
        };
        reads_held
            || self
                .type_of(expression)
                .nominal_class(self.db, &self.env)
                .is_some_and(|class| {
                    class
                        .class_literal(self.db)
                        .is_known(self.db, KnownClass::List)
                })
    }

    fn is_standard_library_callee(&self, callee: Type<'db>) -> bool {
        match callee {
            Type::FunctionLiteral(function) => {
                super::is_standard_library(self.db, function.program_file(self.db))
            }
            Type::ClassLiteral(class) => {
                super::is_standard_library(self.db, class.program_file(self.db))
            }
            Type::BoundMethod(method) => method.function(self.db).is_some_and(|function| {
                super::is_standard_library(self.db, function.program_file(self.db))
            }),
            _ => false,
        }
    }

    fn call_may(&self, call: &ast::ExprCall) -> bool {
        let callee = self.type_of(&call.func);
        let arguments: Vec<&ast::Expr> = call
            .arguments
            .args
            .iter()
            .chain(call.arguments.keywords.iter().map(|keyword| &keyword.value))
            .collect();
        // a function handed to the call may be called with what holds the tests
        let handed_may = arguments.iter().any(|argument| {
            !matches!(argument, ast::Expr::Lambda(_))
                && matches!(
                    self.type_of(argument),
                    Type::FunctionLiteral(_) | Type::BoundMethod(_)
                )
                && !self.is_standard_library_callee(self.type_of(argument))
                && self.callee_may(self.type_of(argument))
        });
        if handed_may {
            return true;
        }
        if !self.is_standard_library_callee(callee) {
            return self.callee_may(callee);
        }
        if self.keeps_tests(callee) {
            return false;
        }
        let receiver = match call.func.as_ref() {
            ast::Expr::Attribute(attribute) => Some(attribute.value.as_ref()),
            _ => None,
        };
        // a method of a `list` may change it, whatever holds it, unless it is one of the module's
        // own that pytest never sees, and changes nothing it is given
        if super::list_method_name(self.db, &self.env, callee).is_some() {
            return !matches!(
                receiver,
                Some(ast::Expr::Name(name))
                    if !self.held.contains(&name.id)
                        && is_own_module_object(self.db, self.typing.body, name)
            );
        }
        receiver.is_some_and(|receiver| self.may_hold_tests(receiver))
            || arguments
                .iter()
                .any(|argument| self.may_hold_tests(argument))
    }

    /// whether `assign` puts the tests back in another order: `items[:] = sorted(items, ...)`
    fn is_reordering(&self, target: &ast::Expr, value: &ast::Expr) -> bool {
        let ast::Expr::Subscript(subscript) = target else {
            return false;
        };
        let ast::Expr::Slice(slice) = subscript.slice.as_ref() else {
            return false;
        };
        let (ast::Expr::Name(list), ast::Expr::Call(call)) = (subscript.value.as_ref(), value)
        else {
            return false;
        };
        slice.lower.is_none()
            && slice.upper.is_none()
            && slice.step.is_none()
            && super::is_known_module_symbol(
                self.db,
                &self.env,
                self.type_of(&call.func),
                KnownModule::Builtins,
                "sorted",
            )
            && matches!(call.arguments.args.first(), Some(ast::Expr::Name(sorted)) if sorted.id == list.id)
    }
}

impl<'ast> ruff_python_ast::visitor::Visitor<'ast> for Effects<'_> {
    fn visit_stmt(&mut self, statement: &'ast ast::Stmt) {
        if self.may {
            return;
        }
        let writes_into = |target: &ast::Expr| {
            matches!(target, ast::Expr::Subscript(_) | ast::Expr::Attribute(_))
        };
        match statement {
            // a function it defines runs where it is called, and is read there
            ast::Stmt::FunctionDef(function) => {
                for decorator in &function.decorator_list {
                    self.visit_expr(&decorator.expression);
                }
            }
            ast::Stmt::Assign(assign)
                if assign.targets.len() == 1
                    && self.is_reordering(&assign.targets[0], &assign.value) =>
            {
                self.visit_expr(&assign.value);
            }
            ast::Stmt::Assign(assign) if assign.targets.iter().any(writes_into) => {
                self.may = true;
            }
            ast::Stmt::Assign(assign) => {
                if self.mentions_held(&assign.value) {
                    assign.targets.iter().for_each(|target| self.hold(target));
                }
                self.visit_expr(&assign.value);
            }
            ast::Stmt::AugAssign(_) => self.may = true,
            ast::Stmt::AnnAssign(assign) if writes_into(&assign.target) => self.may = true,
            ast::Stmt::Delete(delete) if delete.targets.iter().any(writes_into) => {
                self.may = true;
            }
            ast::Stmt::For(for_statement) => {
                if self.mentions_held(&for_statement.iter) {
                    self.hold(&for_statement.target);
                }
                ruff_python_ast::visitor::walk_stmt(self, statement);
            }
            statement => ruff_python_ast::visitor::walk_stmt(self, statement),
        }
    }

    fn visit_expr(&mut self, expression: &'ast ast::Expr) {
        if self.may {
            return;
        }
        match expression {
            // a lambda may be called with what holds the tests
            ast::Expr::Lambda(lambda) => {
                if let Some(parameters) = &lambda.parameters {
                    for parameter in &**parameters {
                        let name = parameter.name().id.clone();
                        if !self.held.contains(&name) {
                            self.held.push(name);
                        }
                    }
                }
                ruff_python_ast::visitor::walk_expr(self, expression);
            }
            ast::Expr::Named(named) => {
                if self.mentions_held(&named.value) {
                    self.hold(&named.target);
                }
                ruff_python_ast::visitor::walk_expr(self, expression);
            }
            ast::Expr::Call(call) => {
                if self.call_may(call) {
                    self.may = true;
                    return;
                }
                ruff_python_ast::visitor::walk_expr(self, expression);
            }
            expression => ruff_python_ast::visitor::walk_expr(self, expression),
        }
    }
}

/// whether `name`, read in `scope`, holds an object of its module's own that nothing else may
/// hold: every binding of it that reaches the read is one at module level of a display or a
/// comprehension, which makes a new object. a function of the module that binds it through
/// `global` is a binding that reaches the read too
fn is_own_module_object<'db>(db: &'db dyn Db, scope: ScopeId<'db>, name: &ast::ExprName) -> bool {
    let file = scope.program_file(db);
    let module = global_scope(db, file);
    let definitions = super::marks::statically_reaching_definitions(db, scope, name);
    if definitions.is_empty() {
        return false;
    }
    let parsed = parsed_module(db, file.python_file(db)).load(db);
    definitions.iter().all(|definition| {
        let DefinitionKind::Assignment(assignment) = definition.kind(db) else {
            return false;
        };
        definition.scope(db) == module
            && matches!(assignment.target(&parsed), ast::Expr::Name(_))
            && matches!(
                assignment.value(&parsed),
                ast::Expr::List(_)
                    | ast::Expr::Dict(_)
                    | ast::Expr::Set(_)
                    | ast::Expr::ListComp(_)
                    | ast::Expr::DictComp(_)
                    | ast::Expr::SetComp(_)
            )
    })
}

/// whether the `addopts` of one of `configurations` may deselect `test` collected under `node`
/// from the run: a `--deselect` its node id starts with, as
/// `_pytest.main.pytest_collection_modifyitems` matches node ids by prefix, a `-m` expression its
/// marks may not match, or a `-k` expression, which is not read
fn may_be_deselected<'db>(
    db: &'db dyn Db,
    node: &CollectionNode<'db>,
    test: Definition<'db>,
    configurations: &[PytestConfiguration<'db>],
) -> bool {
    for configuration in configurations {
        let controls = match configuration.controls {
            ConfiguredControls::Default => continue,
            ConfiguredControls::Read(controls) => controls,
            ConfiguredControls::Unreadable => return true,
        };
        // a run that only collects sets no test up
        if controls.keyword_expression.is_some() || controls.collect_only {
            return true;
        }
        if node_id_may_leave_out(db, node, test, configuration, controls) {
            return true;
        }
        if let Some(expression) = &controls.mark_expression {
            let Selection::Expression(expression) = expression else {
                return true;
            };
            let Some(marks) = test_mark_names(db, node, test) else {
                return true;
            };
            if mark_expression_matches(expression, &marks) != Some(true) {
                return true;
            }
        }
        let Some(left_out) = &controls.left_out else {
            return true;
        };
        let node_ids: Vec<&str> = left_out
            .iter()
            .filter_map(|left_out| match left_out {
                LeftOut::NodeId(node_id) => Some(&**node_id),
                LeftOut::Path(_) | LeftOut::Glob(_) => None,
            })
            .collect();
        if node_ids.is_empty() {
            continue;
        }
        let Some(root) = configuration.directory.as_deref() else {
            return true;
        };
        let Some(id) = test_node_id(db, node, test, root) else {
            return true;
        };
        // a parametrized test's ids go on with `[`, and one of them may be the one left out
        if node_ids.iter().any(|node_id| {
            id.starts_with(node_id)
                || node_id
                    .strip_prefix(id.as_str())
                    .is_some_and(|rest| rest.starts_with('['))
        }) {
            return true;
        }
    }
    false
}

/// whether the positional arguments of `addopts` may leave `test`, collected under `node`, out: a
/// node id among them names only the tests whose ids start with it, of the module it names
fn node_id_may_leave_out<'db>(
    db: &'db dyn Db,
    node: &CollectionNode<'db>,
    test: Definition<'db>,
    configuration: &PytestConfiguration<'db>,
    controls: &PluginControls,
) -> bool {
    let node_ids: Vec<&str> = controls
        .positional
        .iter()
        .filter(|positional| positional.argument.contains("::"))
        .map(|positional| &*positional.argument)
        .collect();
    if node_ids.is_empty() {
        return false;
    }
    let Some(root) = configuration.directory.as_deref() else {
        return true;
    };
    let Some(id) = test_node_id(db, node, test, root) else {
        return true;
    };
    // a path given that names the module has every test of it collected
    if let Some(module) = node.module.file(db).path(db).as_system_path()
        && controls.positional.iter().any(|positional| {
            !positional.argument.contains("::")
                && run_selects(db, root, &[positional.argument.to_string()], module) == Some(true)
        })
    {
        return false;
    }
    let module_id = id.split("::").next().unwrap_or(&id);
    let names_module = |node_id: &str| node_id.split("::").next() == Some(module_id);
    node_ids.iter().any(|node_id| names_module(node_id))
        && !node_ids.iter().any(|node_id| {
            names_module(node_id)
                && (id.starts_with(node_id)
                    || node_id
                        .strip_prefix(id.as_str())
                        .is_some_and(|rest| rest.starts_with('[')))
        })
}

/// the node id pytest gives `test` collected under `node`, relative to `root`
fn test_node_id<'db>(
    db: &'db dyn Db,
    node: &CollectionNode<'db>,
    test: Definition<'db>,
    root: &SystemPath,
) -> Option<String> {
    let path = node.module.file(db).path(db).as_system_path()?;
    let mut id = path.strip_prefix(root).ok()?.as_str().replace('\\', "/");
    for binding in node.bindings.iter().rev() {
        let symbol = binding.place(db).as_symbol()?;
        id.push_str("::");
        id.push_str(place_table(db, binding.scope(db)).symbol(symbol).name());
    }
    let symbol = test.place(db).as_symbol()?;
    id.push_str("::");
    id.push_str(place_table(db, test.scope(db)).symbol(symbol).name());
    Some(id)
}

/// the names of the marks pytest gives `test` collected under `node`, `None` when they may be any
/// (see [`test_applied_marks`])
fn test_mark_names<'db>(
    db: &'db dyn Db,
    node: &CollectionNode<'db>,
    test: Definition<'db>,
) -> Option<FxHashSet<String>> {
    let applied = test_applied_marks(db, node, test);
    Some(applied.names()?.iter().map(ToString::to_string).collect())
}

/// the marks pytest gives `test` collected under `node`: those of its decorators, its classes' and
/// their bases', and its module's `pytestmark`, and those the bodies that bind the test and its
/// classes give them after (see [`scope_applied`]). a class the checker cannot see around it may
/// give it a mark of any name
pub(super) fn test_applied_marks<'db>(
    db: &'db dyn Db,
    node: &CollectionNode<'db>,
    test: Definition<'db>,
) -> AppliedMarks {
    let env = ProgramEnvironment::from_file(node.module);
    let DefinitionKind::Function(function) = test.kind(db) else {
        return AppliedMarks::any();
    };
    let mut applied = AppliedMarks::default();
    let parsed = parsed_module(db, test.python_file(db)).load(db);
    for decorator in &function.node(&parsed).decorator_list {
        applied.add(&decorator_applied(db, &env, test, &decorator.expression));
    }
    for binding in std::iter::once(&test).chain(&node.bindings) {
        if let Some(symbol) = binding.place(db).as_symbol() {
            let name = place_table(db, binding.scope(db)).symbol(symbol).name();
            applied.add(&scope_applied(db, binding.scope(db)).of(name));
        }
    }
    let Some(marking) = marking_classes_of(db, &node.classes) else {
        return AppliedMarks::any();
    };
    for class in marking {
        let DefinitionKind::Class(class_ref) = class.kind(db) else {
            return AppliedMarks::any();
        };
        let parsed = parsed_module(db, class.python_file(db)).load(db);
        let class_node = class_ref.node(&parsed);
        for decorator in &class_node.decorator_list {
            applied.add(&decorator_applied(db, &env, class, &decorator.expression));
        }
        let body = semantic_index(db, class.program_file(db))
            .node_scope(NodeWithScopeRef::Class(class_node))
            .to_scope_id(db, class.program_file(db));
        applied.add(&pytestmark_applied(db, &env, body));
    }
    applied.add(&pytestmark_applied(db, &env, global_scope(db, node.module)));
    if node.open {
        applied.open_names();
    }
    applied
}

/// whether a body binding `name` by `binding` gives what it binds a mark that may have pytest
/// skip it (see [`scope_applied`])
fn binding_applies_skip<'db>(db: &'db dyn Db, binding: Definition<'db>, name: &Name) -> bool {
    scope_applied(db, binding.scope(db)).of(name).may_skip
}

/// whether the `-m` expression `expression` matches a test with the marks `marks`
/// (`_pytest.mark.expression`), or `None` when it is not read: a mark matched by its arguments,
/// or an expression pytest refuses
fn mark_expression_matches(expression: &str, marks: &FxHashSet<String>) -> Option<bool> {
    #[derive(Debug, PartialEq)]
    enum Token<'a> {
        Open,
        Close,
        And,
        Or,
        Not,
        Ident(&'a str),
    }

    fn tokens(expression: &str) -> Option<Vec<Token<'_>>> {
        let mut tokens = Vec::new();
        let mut rest = expression;
        loop {
            rest = rest.trim_start();
            let Some(first) = rest.chars().next() else {
                return Some(tokens);
            };
            if first == '(' {
                tokens.push(Token::Open);
                rest = &rest[1..];
                continue;
            }
            if first == ')' {
                tokens.push(Token::Close);
                rest = &rest[1..];
                continue;
            }
            let length = rest
                .char_indices()
                .find(|(_, character)| {
                    !(character.is_alphanumeric()
                        || matches!(
                            character,
                            '_' | ':' | '+' | '-' | '.' | '[' | ']' | '\\' | '/'
                        ))
                })
                .map_or(rest.len(), |(index, _)| index);
            if length == 0 {
                return None;
            }
            tokens.push(match &rest[..length] {
                "and" => Token::And,
                "or" => Token::Or,
                "not" => Token::Not,
                ident => Token::Ident(ident),
            });
            rest = &rest[length..];
        }
    }

    struct Parser<'t, 'a> {
        tokens: &'t [Token<'a>],
        position: usize,
        marks: &'t FxHashSet<String>,
    }

    impl Parser<'_, '_> {
        fn peek(&self) -> Option<&Token<'_>> {
            self.tokens.get(self.position)
        }

        fn or(&mut self) -> Option<bool> {
            let mut value = self.and()?;
            while self.peek() == Some(&Token::Or) {
                self.position += 1;
                value |= self.and()?;
            }
            Some(value)
        }

        fn and(&mut self) -> Option<bool> {
            let mut value = self.not()?;
            while self.peek() == Some(&Token::And) {
                self.position += 1;
                value &= self.not()?;
            }
            Some(value)
        }

        fn not(&mut self) -> Option<bool> {
            match self.peek()? {
                Token::Not => {
                    self.position += 1;
                    Some(!self.not()?)
                }
                Token::Open => {
                    self.position += 1;
                    let value = self.or()?;
                    (self.peek() == Some(&Token::Close)).then_some(())?;
                    self.position += 1;
                    Some(value)
                }
                Token::Ident(ident) => {
                    let value = self.marks.contains(*ident);
                    self.position += 1;
                    // a mark matched by its arguments, `mark(key=value)`, is not read
                    if self.peek() == Some(&Token::Open) {
                        return None;
                    }
                    Some(value)
                }
                Token::Close | Token::And | Token::Or => None,
            }
        }
    }

    // an empty expression selects every test, while one of whitespace alone is false
    if expression.is_empty() {
        return Some(true);
    }
    let tokens = tokens(expression)?;
    if tokens.is_empty() {
        return Some(false);
    }
    let mut parser = Parser {
        tokens: &tokens,
        position: 0,
        marks,
    };
    let value = parser.or()?;
    (parser.position == tokens.len()).then_some(value)
}

/// the strings `name` holds in `module`, bound once to a list or tuple of string literals and never
/// read again, or `None` when it may hold others. a name the module does not bind holds none
fn literal_paths<'db>(
    db: &'db dyn Db,
    module: ProgramFile<'db>,
    name: &str,
) -> Option<Vec<String>> {
    let scope = global_scope(db, module);
    let table = place_table(db, scope);
    let Some(symbol) = table.symbol_id(name) else {
        return Some(Vec::new());
    };
    // anything that reads the list, such as `append`, may change it
    if table.symbol(symbol).is_used() {
        return None;
    }
    let use_def = use_def_map(db, scope);
    let resolution =
        DefinitionResolution::from_bindings(db, use_def.end_of_scope_symbol_bindings(symbol));
    let [binding] = resolution.definitions() else {
        return None;
    };
    let parsed = parsed_module(db, module.python_file(db)).load(db);
    let value = super::plugins::assigned_value(db, *binding, &parsed)?;
    let elements = match value {
        ast::Expr::List(list) => &list.elts,
        ast::Expr::Tuple(tuple) => &tuple.elts,
        _ => return None,
    };
    elements
        .iter()
        .map(|element| match element {
            ast::Expr::StringLiteral(literal) => Some(literal.value.to_str().to_owned()),
            _ => None,
        })
        .collect()
}

/// whether pytest may skip `test` collected under `node` before it sets its fixtures up: by a mark
/// pytest gives it that may skip it (see [`test_applied_marks`] and [`super::mark_may_skip`]), or
/// as importing its module, or a package it is in, may skip the whole module (see
/// [`module_skips`])
pub(super) fn may_be_skipped<'db>(
    db: &'db dyn Db,
    node: &CollectionNode<'db>,
    test: Definition<'db>,
) -> bool {
    test_applied_marks(db, node, test).may_skip
        || module_skips(db, node.module)
        || package_skips(db, node.module)
}

/// whether importing `module` may skip it, or stop it in a way that runs none of its tests: a call
/// of pytest's `skip`, `importorskip`, `fail` or `exit`, a `raise`, or an import of a module of the
/// project that may itself skip, that may run when the module or a class body in it runs, wherever
/// in an expression it is. pytest's collector takes a raised `Skipped` or `unittest.SkipTest` for a
/// skip of the module and any other exception for an error that runs none of its tests. the callee
/// is read through what the names it is spelled with resolve to, so a method of that name is no
/// skip, and what may run is read as it is at runtime (see [`super::marks::range_may_run`])
#[salsa::tracked(
    returns(copy),
    cycle_initial = |_, _, _, _| false,
    heap_size = ruff_memory_usage::heap_size,
)]
pub(super) fn module_skips<'db>(db: &'db dyn Db, module: ProgramFile<'db>) -> bool {
    struct Skips<'a, 'db> {
        db: &'db dyn Db,
        index: &'a ty_python_core::SemanticIndex<'db>,
        module: ProgramFile<'db>,
        scope: ty_python_core::scope::FileScopeId,
        /// whether annotations are evaluated where they are written: below python 3.14, without
        /// `from __future__ import annotations`
        evaluates_annotations: bool,
        found: bool,
    }

    impl Skips<'_, '_> {
        fn may_run(&self, range: ruff_text_size::TextRange) -> bool {
            super::marks::range_may_run(
                self.db,
                self.scope.to_scope_id(self.db, self.module),
                range,
            )
        }

        /// visits `body` in the scope `scope`
        fn visit_in(
            &mut self,
            scope: ty_python_core::scope::FileScopeId,
            visit: impl FnOnce(&mut Self),
        ) {
            let outer = std::mem::replace(&mut self.scope, scope);
            visit(self);
            self.scope = outer;
        }

        fn visit_annotation(&mut self, annotation: Option<&ast::Expr>) {
            if self.evaluates_annotations
                && let Some(annotation) = annotation
            {
                ruff_python_ast::visitor::Visitor::visit_expr(self, annotation);
            }
        }
    }

    impl<'ast> ruff_python_ast::visitor::Visitor<'ast> for Skips<'_, '_> {
        fn visit_stmt(&mut self, statement: &'ast ast::Stmt) {
            if self.found {
                return;
            }
            match statement {
                ast::Stmt::FunctionDef(function) => {
                    // the decorators, defaults and, where they are evaluated, annotations run
                    // where the function is defined
                    for decorator in &function.decorator_list {
                        self.visit_expr(&decorator.expression);
                    }
                    for parameter in &*function.parameters {
                        if let Some(default) = parameter.default() {
                            self.visit_expr(default);
                        }
                    }
                    for parameter in &*function.parameters {
                        self.visit_annotation(parameter.annotation());
                    }
                    self.visit_annotation(function.returns.as_deref());
                }
                ast::Stmt::ClassDef(class) => {
                    for decorator in &class.decorator_list {
                        self.visit_expr(&decorator.expression);
                    }
                    if let Some(arguments) = &class.arguments {
                        for argument in &arguments.args {
                            self.visit_expr(argument);
                        }
                        for keyword in &arguments.keywords {
                            self.visit_expr(&keyword.value);
                        }
                    }
                    let body = self.index.node_scope(NodeWithScopeRef::Class(class));
                    self.visit_in(body, |skips| skips.visit_body(&class.body));
                }
                ast::Stmt::AnnAssign(assign) => {
                    self.visit_annotation(Some(&assign.annotation));
                    self.visit_expr(&assign.target);
                    if let Some(value) = &assign.value {
                        self.visit_expr(value);
                    }
                }
                ast::Stmt::Raise(raise) => {
                    if self.may_run(raise.range) {
                        self.found = true;
                    }
                }
                ast::Stmt::Import(import) => {
                    for alias in &import.names {
                        if let Some(name) = ModuleName::new(&alias.name.id)
                            && self.may_run(import.range)
                            && imports_skipping_module(self.db, self.module, &name)
                        {
                            self.found = true;
                        }
                    }
                }
                ast::Stmt::ImportFrom(import) => {
                    let file = self.module;
                    let importing =
                        ImportingFile::File(file.file(self.db), file.resolver_environment(self.db));
                    if let Ok(name) = ModuleName::from_import_statement(self.db, importing, import)
                        && self.may_run(import.range)
                    {
                        let submodules = import
                            .names
                            .iter()
                            .filter_map(|alias| ModuleName::new(&alias.name.id))
                            .map(|alias| name.join(&alias));
                        if std::iter::once(name.clone())
                            .chain(submodules)
                            .any(|name| imports_skipping_module(self.db, self.module, &name))
                        {
                            self.found = true;
                        }
                    }
                }
                statement => ruff_python_ast::visitor::walk_stmt(self, statement),
            }
        }

        fn visit_expr(&mut self, expression: &'ast ast::Expr) {
            if self.found {
                return;
            }
            match expression {
                // a lambda's defaults run where it is written, and its body when it is called
                ast::Expr::Lambda(lambda) => {
                    if let Some(parameters) = &lambda.parameters {
                        for parameter in &**parameters {
                            if let Some(default) = parameter.default() {
                                self.visit_expr(default);
                            }
                        }
                    }
                }
                // a comprehension's first iterable runs where it is written, and the rest in a
                // scope of its own, when it is a list, set or dict comprehension, which runs at
                // once, or when a generator is consumed
                ast::Expr::ListComp(ast::ExprListComp {
                    elt, generators, ..
                })
                | ast::Expr::SetComp(ast::ExprSetComp {
                    elt, generators, ..
                }) => {
                    let scope = match expression {
                        ast::Expr::ListComp(comprehension) => {
                            NodeWithScopeRef::ListComprehension(comprehension)
                        }
                        ast::Expr::SetComp(comprehension) => {
                            NodeWithScopeRef::SetComprehension(comprehension)
                        }
                        _ => return,
                    };
                    self.visit_comprehension(scope, generators, &[elt]);
                }
                ast::Expr::DictComp(comprehension) => {
                    let scope = NodeWithScopeRef::DictComprehension(comprehension);
                    let elements: Vec<&ast::Expr> = comprehension
                        .key
                        .as_deref()
                        .into_iter()
                        .chain(std::iter::once(&*comprehension.value))
                        .collect();
                    self.visit_comprehension(scope, &comprehension.generators, &elements);
                }
                ast::Expr::Generator(generator) => {
                    if let Some(first) = generator.generators.first() {
                        self.visit_expr(&first.iter);
                    }
                }
                ast::Expr::Call(call) => {
                    let scope = self.scope.to_scope_id(self.db, self.module);
                    if (calls_skip(self.db, scope, &call.func)
                        || imported_by_call(self.db, scope, call).is_some_and(|name| {
                            imports_skipping_module(self.db, self.module, &name)
                        }))
                        && self.may_run(call.range())
                    {
                        self.found = true;
                        return;
                    }
                    ruff_python_ast::visitor::walk_expr(self, expression);
                }
                expression => ruff_python_ast::visitor::walk_expr(self, expression),
            }
        }
    }

    impl Skips<'_, '_> {
        fn visit_comprehension(
            &mut self,
            scope: NodeWithScopeRef<'_>,
            generators: &[ast::Comprehension],
            elements: &[&ast::Expr],
        ) {
            use ruff_python_ast::visitor::Visitor;
            let Some((first, rest)) = generators.split_first() else {
                return;
            };
            self.visit_expr(&first.iter);
            let comprehension = self.index.node_scope(scope);
            self.visit_in(comprehension, |skips| {
                for condition in &first.ifs {
                    skips.visit_expr(condition);
                }
                for generator in rest {
                    skips.visit_expr(&generator.iter);
                    for condition in &generator.ifs {
                        skips.visit_expr(condition);
                    }
                }
                for element in elements {
                    skips.visit_expr(element);
                }
            });
        }
    }

    let _home = super::project::HomeComputation::enter("pytest::nodes::module_skips");
    let parsed = parsed_module(db, module.python_file(db)).load(db);
    let index = semantic_index(db, module);
    let future_annotations = parsed.suite().iter().any(|statement| {
        matches!(statement, ast::Stmt::ImportFrom(import)
            if import.module.as_deref() == Some("__future__")
                && import.names.iter().any(|alias| alias.name.as_str() == "annotations"))
    });
    let mut skips = Skips {
        db,
        index,
        module,
        scope: ty_python_core::scope::FileScopeId::global(),
        evaluates_annotations: !future_annotations
            && module.python_version(db) < ruff_python_ast::PythonVersion::PY314,
        found: false,
    };
    ruff_python_ast::visitor::Visitor::visit_body(&mut skips, parsed.suite());
    skips.found
}

/// whether importing the module `name` from `importer` imports a module of the project whose import
/// may skip (see [`module_skips`]): the module, or one of the packages it is in, which are imported
/// before it
fn imports_skipping_module<'db>(
    db: &'db dyn Db,
    importer: ProgramFile<'db>,
    name: &ModuleName,
) -> bool {
    let importing = ImportingFile::File(importer.file(db), importer.resolver_environment(db));
    name.ancestors().any(|name| {
        let Some(module) = resolve_module(db, importing, &name) else {
            return false;
        };
        module
            .search_path(db)
            .is_some_and(ty_module_resolver::SearchPath::is_first_party)
            && module.file(db).is_some_and(|file| {
                module_skips(db, ProgramFile::new(db, file, importer.program(db)))
            })
    })
}

/// whether importing one of the packages the test module `module` is in may skip, which pytest
/// imports before the module (see [`module_skips`]): each directory up from the module's that holds
/// an `__init__.py`
fn package_skips<'db>(db: &'db dyn Db, module: ProgramFile<'db>) -> bool {
    let Some(path) = module.file(db).path(db).as_system_path() else {
        return false;
    };
    let mut directory = path.parent();
    while let Some(package) = directory
        && let Ok(init) = system_path_to_file(db, package.join("__init__.py"))
    {
        if module_skips(db, ProgramFile::new(db, init, module.program(db))) {
            return true;
        }
        directory = package.parent();
    }
    false
}

/// the module `call`, written in `scope`, imports: one named by a string literal it is handed first
/// when it calls `importlib.import_module` or the builtin `__import__`, read through what the names
/// it is spelled with resolve to
fn imported_by_call<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
    call: &ast::ExprCall,
) -> Option<ModuleName> {
    let Some(ast::Expr::StringLiteral(literal)) = call.arguments.args.first() else {
        return None;
    };
    let name = ModuleName::new(literal.value.to_str())?;
    let file = scope.program_file(db);
    let mut visited = FxHashSet::default();
    let values = resolved_values(db, scope, &call.func, &mut visited);
    let importlib = module_global_definitions(db, file, "importlib", "import_module");
    let imports = values.iter().any(
        |value| matches!(value, Resolved::Definition(definition) if importlib.contains(definition)),
    ) || (values.is_empty()
        && matches!(call.func.as_ref(), ast::Expr::Name(callee)
            if callee.id == "__import__"
                && super::marks::statically_reaching_definitions(db, scope, callee).is_empty()));
    imports.then_some(name)
}

/// the definitions of what the module `module`, as `importer` resolves it, binds to `name`
fn module_global_definitions<'db>(
    db: &'db dyn Db,
    importer: ProgramFile<'db>,
    module: &str,
    name: &str,
) -> Vec<Definition<'db>> {
    let importing = ImportingFile::File(importer.file(db), importer.resolver_environment(db));
    let Some(file) = ModuleName::new(module)
        .and_then(|module| resolve_module(db, importing, &module))
        .and_then(|module| module.file(db))
    else {
        return Vec::new();
    };
    crate::place::definitions::definitions_for_module_global(
        db,
        ProgramFile::new(db, file, importer.program(db)),
        name,
    )
    .map(|resolution| resolution.definitions().to_vec())
    .unwrap_or_default()
}

/// whether `callee`, written in `scope`, is pytest's `skip`, `importorskip`, `fail` or `exit`
/// (`_pytest.outcomes`), read through what the names it is spelled with resolve to
fn calls_skip<'db>(db: &'db dyn Db, scope: ScopeId<'db>, callee: &ast::Expr) -> bool {
    let mut visited = FxHashSet::default();
    resolved_values(db, scope, callee, &mut visited)
        .into_iter()
        .any(|value| match value {
            // pytest 9 binds these to instances of classes of their own, earlier versions to
            // functions
            Resolved::Definition(definition) => {
                definition.place(db).as_symbol().is_some_and(|symbol| {
                    matches!(
                        place_table(db, definition.scope(db))
                            .symbol(symbol)
                            .name()
                            .as_str(),
                        "skip" | "importorskip" | "fail" | "exit"
                    )
                }) && file_to_module(db, definition.program_file(db).resolver_file(db))
                    .is_some_and(|module| module.name(db).as_str() == "_pytest.outcomes")
            }
            Resolved::Module(..) => false,
        })
}

/// a value whose truth at runtime the checker reads apart from its type
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RuntimeName {
    /// `sys.version_info`
    VersionInfo,
    /// `sys.platform`, which may be any at runtime
    Platform,
    /// `typing.TYPE_CHECKING`, or a module's own `TYPE_CHECKING = False`, false at runtime
    TypeChecking,
}

/// which of the values [`RuntimeName`] names `expression`, written in `scope`, resolves to, read
/// through what the names it is spelled with resolve to
pub(super) fn runtime_name<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
    expression: &ast::Expr,
) -> Option<RuntimeName> {
    let mut visited = FxHashSet::default();
    let values = resolved_values(db, scope, expression, &mut visited);
    let named = |definition: Definition<'db>| {
        let symbol = definition.place(db).as_symbol()?;
        let name = place_table(db, definition.scope(db))
            .symbol(symbol)
            .name()
            .clone();
        let module = file_to_module(db, definition.program_file(db).resolver_file(db))
            .map(|module| module.name(db).to_string());
        Some((name, module))
    };
    let mut found = None;
    for value in values {
        let Resolved::Definition(definition) = value else {
            return None;
        };
        let (name, module) = named(definition)?;
        let runtime_name = match (name.as_str(), module.as_deref()) {
            ("version_info", Some("sys")) => RuntimeName::VersionInfo,
            ("platform", Some("sys")) => RuntimeName::Platform,
            ("TYPE_CHECKING", Some("typing" | "typing_extensions")) => RuntimeName::TypeChecking,
            ("TYPE_CHECKING", _) => {
                let parsed = parsed_module(db, definition.python_file(db)).load(db);
                match super::plugins::assigned_value(db, definition, &parsed) {
                    Some(ast::Expr::BooleanLiteral(literal)) if !literal.value => {
                        RuntimeName::TypeChecking
                    }
                    _ => return None,
                }
            }
            _ => return None,
        };
        if found.is_some_and(|found| found != runtime_name) {
            return None;
        }
        found = Some(runtime_name);
    }
    found
}

/// whether `expression`, written in `file`, may be the global `name` of the module `known`: an
/// attribute of the module or a name imported from it, as the names it is spelled with resolve. an
/// attribute `name` of a value that resolves to nothing known, as one other than a module does, may
/// be it
pub(super) fn may_be_module_global<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    expression: &ast::Expr,
    known: KnownModule,
    name: &str,
) -> bool {
    let values = resolved_values(
        db,
        global_scope(db, file),
        expression,
        &mut FxHashSet::default(),
    );
    if values.is_empty() {
        return matches!(expression, ast::Expr::Attribute(attribute)
            if attribute.attr.as_str() == name);
    }
    values.iter().any(|value| match value {
        Resolved::Definition(definition) => {
            definition.scope(db).file_scope_id(db).is_global()
                && definition.place(db).as_symbol().is_some_and(|symbol| {
                    place_table(db, definition.scope(db)).symbol(symbol).name() == name
                })
                && file_to_module(db, definition.program_file(db).resolver_file(db))
                    .is_some_and(|module| module.is_known(db, known))
        }
        Resolved::Module(..) => false,
    })
}

/// what an expression resolves to: a module, or the definitions that bind it
pub(super) enum Resolved<'db> {
    /// a module, imported in the file of the definition the import is
    Module(ModuleName, ProgramFile<'db>),
    Definition(Definition<'db>),
}

/// what `expression`, written in `scope`, may resolve to, through names, imports, module
/// attributes and assignments. what none of those reach resolves to nothing
pub(super) fn resolved_values<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
    expression: &ast::Expr,
    visited: &mut FxHashSet<Definition<'db>>,
) -> Vec<Resolved<'db>> {
    match expression {
        ast::Expr::Name(name) => super::marks::statically_reaching_definitions(db, scope, name)
            .into_iter()
            .flat_map(|definition| definition_values(db, definition, visited))
            .collect(),
        ast::Expr::Attribute(attribute) => resolved_values(db, scope, &attribute.value, visited)
            .into_iter()
            .flat_map(|value| match value {
                Resolved::Module(module, file) => {
                    module_attribute(db, &module, file, attribute.attr.id(), visited)
                }
                Resolved::Definition(_) => Vec::new(),
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// what `definition` binds (see [`resolved_values`])
pub(super) fn definition_values<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    visited: &mut FxHashSet<Definition<'db>>,
) -> Vec<Resolved<'db>> {
    if !visited.insert(definition) {
        return Vec::new();
    }
    let parsed = parsed_module(db, definition.python_file(db)).load(db);
    let file = definition.program_file(db);
    match definition.kind(db) {
        DefinitionKind::Import(import) => {
            let alias = import.alias(&parsed);
            let Some(name) = ModuleName::new(&alias.name.id) else {
                return Vec::new();
            };
            // `import a.b` binds `a`, `import a.b as c` binds `a.b`
            let module = if alias.asname.is_some() {
                Some(name)
            } else {
                ModuleName::new(name.first_component())
            };
            module
                .map(|module| Resolved::Module(module, file))
                .into_iter()
                .collect()
        }
        DefinitionKind::ImportFrom(import) => {
            let importing_file = ImportingFile::File(file.file(db), file.resolver_environment(db));
            let Ok(module) =
                ModuleName::from_import_statement(db, importing_file, import.import(&parsed))
            else {
                return Vec::new();
            };
            let name = import.alias(&parsed).name.id.clone();
            module_attribute(db, &module, file, &name, visited)
        }
        DefinitionKind::Assignment(assignment) if assignment.unpack().is_none() => {
            let values =
                resolved_values(db, definition.scope(db), assignment.value(&parsed), visited);
            if values.is_empty() {
                vec![Resolved::Definition(definition)]
            } else {
                values
            }
        }
        _ => vec![Resolved::Definition(definition)],
    }
}

/// what the attribute `name` of `module`, imported in `importing`, resolves to: what the module
/// binds to it, or else its submodule of that name. a module outside the standard library is read
/// by its source file where it has one, which is what runs, rather than by a stub that declares its
/// types, as a stub package such as `django-stubs` does
fn module_attribute<'db>(
    db: &'db dyn Db,
    module: &ModuleName,
    importing: ProgramFile<'db>,
    name: &ast::name::Name,
    visited: &mut FxHashSet<Definition<'db>>,
) -> Vec<Resolved<'db>> {
    let importing_file =
        ImportingFile::File(importing.file(db), importing.resolver_environment(db));
    let Some(resolved) = resolve_module(db, importing_file, module) else {
        return Vec::new();
    };
    let resolved = if resolved.file(db).is_some_and(|file| file.is_stub(db))
        && !resolved
            .search_path(db)
            .is_some_and(ty_module_resolver::SearchPath::is_standard_library)
    {
        resolve_real_module(db, importing_file, module)
            .filter(|real| real.file(db).is_some())
            .unwrap_or(resolved)
    } else {
        resolved
    };
    let Some(file) = resolved.file(db) else {
        return Vec::new();
    };
    let file = ProgramFile::new(db, file, importing.program(db));
    if let Some(resolution) =
        crate::place::definitions::definitions_for_module_global(db, file, name)
        && !resolution.definitions().is_empty()
    {
        return resolution
            .definitions()
            .iter()
            .flat_map(|definition| definition_values(db, *definition, visited))
            .collect();
    }
    ModuleName::new(name)
        .map(|submodule| Resolved::Module(module.join(&submodule), importing))
        .into_iter()
        .collect()
}

/// the classes of the hierarchy of `class` the checker can see
fn visible_hierarchy<'db>(db: &'db dyn Db, class: Definition<'db>) -> Vec<Definition<'db>> {
    original_class_type(db, class)
        .into_iter()
        .flat_map(|class| class.iter_mro(db))
        .filter_map(ClassBase::into_class)
        .filter(|base| !base.is_object(db))
        .filter_map(|base| base.static_class_literal_and_specialization(db))
        .map(|(base, _)| base.definition(db))
        .collect()
}

/// patterns of the names or paths of directories
type Patterns = Box<[Box<str>]>;

/// pytest's default `norecursedirs`
const DEFAULT_NORECURSEDIRS: [&str; 9] = [
    "*.egg",
    ".*",
    "_darcs",
    "build",
    "CVS",
    "dist",
    "node_modules",
    "venv",
    "{arch}",
];

/// the directories below the first-party root `root` a run of pytest looks in for tests, each with
/// the `norecursedirs` it leaves out below them, `None` when those are not known, for every
/// configuration the run may use: what every set of paths the run may be given selects (see
/// [`given_paths`]), taken from the configuration's directory, where the run is taken to start. a
/// `glob` pattern among them has the run look anywhere below `root`, and a file in the directory
/// it is in. what is walked may be more than a run looks in, and [`module_may_be_left_out`] has a
/// module only some run looks in collected only maybe
fn walks<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
    root: &SystemPath,
) -> Vec<(SystemPathBuf, Option<Patterns>)> {
    let mut walks = Vec::new();
    for configuration in pytest_configurations(db, root, project_root(db, program, root)) {
        let norecursedirs = configured_norecursedirs(&configuration);
        let candidates = given_paths(&configuration);
        let mut starts: Vec<SystemPathBuf> = Vec::new();
        match (configuration.directory.as_deref(), candidates) {
            (Some(directory), Some(candidates)) => {
                for testpaths in candidates {
                    for start in testpath_starts(db, directory, &testpaths) {
                        // what is below `root`, or `root` itself when it is below the start
                        let start = if start.starts_with(root) {
                            start
                        } else if root.starts_with(&start) {
                            root.to_path_buf()
                        } else {
                            continue;
                        };
                        if !starts.contains(&start) {
                            starts.push(start);
                        }
                    }
                }
            }
            _ => starts.push(root.to_path_buf()),
        }
        for start in starts {
            let walk = (start, norecursedirs.clone());
            if !walks.contains(&walk) {
                walks.push(walk);
            }
        }
    }
    walks
}

/// the `norecursedirs` of `configuration`, `None` when they are not known
fn configured_norecursedirs(configuration: &PytestConfiguration<'_>) -> Option<Patterns> {
    match configuration.options {
        Some(options) => options
            .norecursedirs
            .values(&DEFAULT_NORECURSEDIRS)
            .map(|values| values.into_iter().map(Box::from).collect()),
        None => Some(DEFAULT_NORECURSEDIRS.into_iter().map(Box::from).collect()),
    }
}

/// every set of paths a run of pytest given no path on its command line, using `configuration`,
/// may be given, each relative to the configuration's directory, `None` when they are not known:
/// the positional arguments of `addopts`, which pytest collects in place of `testpaths`, or, when
/// each of those may be an option's value instead (see [`Positional::certain`]), any one of them
/// that is a path or what `testpaths` gives. a node id is taken for the path of its module
fn given_paths(configuration: &PytestConfiguration<'_>) -> Option<Vec<Vec<String>>> {
    let testpaths = || configuration.options?.testpaths.candidates(&[]);
    match configuration.controls {
        ConfiguredControls::Default => testpaths(),
        ConfiguredControls::Read(controls) => positional_paths(controls, testpaths),
        ConfiguredControls::Unreadable => None,
    }
}

/// every set of paths the positional arguments of `addopts` in `controls` may give a run: those
/// that certainly are paths, or else any one of those that may be, or what `otherwise` gives, as
/// the run takes when none is. a node id is taken for the path of its module
fn positional_paths(
    controls: &PluginControls,
    otherwise: impl FnOnce() -> Option<Vec<Vec<String>>>,
) -> Option<Vec<Vec<String>>> {
    let path = |positional: &Positional| {
        let argument = &*positional.argument;
        argument.split("::").next().unwrap_or(argument).to_string()
    };
    let certain: Vec<String> = controls
        .positional
        .iter()
        .filter(|positional| positional.certain)
        .map(path)
        .collect();
    if !certain.is_empty() {
        return Some(vec![certain]);
    }
    let mut given: Vec<Vec<String>> = controls
        .positional
        .iter()
        .map(|positional| vec![path(positional)])
        .collect();
    given.extend(otherwise()?);
    Some(given)
}

/// whether a run of pytest given no path, from `invocation`, may collect the test module `module`:
/// for some configuration the run may use, a walk of the paths it may be given finds the module,
/// by its path or by the file its path reaches through a symbolic link, and nothing certainly
/// leaves the module out (see [`certainly_ignored`]). a run uses `testpaths` only when it is made
/// from the configuration's directory, and looks in `invocation` itself otherwise. a
/// `pytest_ignore_collect` hook other than pytest's own may decide otherwise, and so may collect it
pub(super) fn run_may_collect<'db>(
    db: &'db dyn Db,
    module: ProgramFile<'db>,
    invocation: &SystemPath,
) -> bool {
    let program = module.program(db);
    let Some(path) = module.file(db).path(db).as_system_path() else {
        return true;
    };
    if ignore_hooks_may_decide(db, module) {
        return true;
    }
    let canonical = db.system().canonicalize_path(path).ok();
    for configuration in pytest_configurations(db, invocation, Some(invocation)) {
        let given = if configuration.directory.as_deref() == Some(invocation) {
            given_paths(&configuration)
        } else {
            match configuration.controls {
                ConfiguredControls::Default => Some(vec![Vec::new()]),
                ConfiguredControls::Read(controls) => {
                    positional_paths(controls, || Some(vec![Vec::new()]))
                }
                ConfiguredControls::Unreadable => None,
            }
        };
        let Some(given) = given else {
            return true;
        };
        if certainly_ignored(db, module, path, &configuration, invocation) {
            continue;
        }
        let norecursedirs = configured_norecursedirs(&configuration);
        for paths in given {
            for start in testpath_starts(db, invocation, &paths) {
                let Ok(start) = system_path_to_directory(db, &start) else {
                    continue;
                };
                let found =
                    &collected_files(db, program, start, norecursedirs.clone()).test_modules;
                if found.contains(&module) {
                    return true;
                }
                // a module found through a symbolic link is the file the link reaches
                let reaches_module = |found: &ProgramFile<'db>| {
                    let Some(found) = found.file(db).path(db).as_system_path() else {
                        return false;
                    };
                    found.file_name() == path.file_name()
                        && canonical.is_some()
                        && db.system().canonicalize_path(found).ok() == canonical
                };
                if found.iter().any(reaches_module) {
                    return true;
                }
            }
        }
    }
    false
}

/// whether a `pytest_ignore_collect` hook other than pytest's own, of a `conftest.py` or plugin
/// that may serve `module`, may decide whether pytest collects it, whatever `collect_ignore` and
/// `norecursedirs` say
fn ignore_hooks_may_decide<'db>(db: &'db dyn Db, module: ProgramFile<'db>) -> bool {
    module_hook_scopes(db, module)
        .iter()
        .any(|scope| implements_hook(db, *scope, IGNORE_HOOK))
}

/// whether a run from `invocation` using `configuration` certainly leaves out `module`, at `path`,
/// which it does not collect as a path it is given: as it looks in each directory down to the
/// module, the `collect_ignore` or `collect_ignore_glob` the nearest `conftest.py` that binds it
/// above that directory gives lists the directory or module next in the way, or an `--ignore` or
/// `--ignore-glob` of the configuration's `addopts` names the module or a directory it is in
/// (`_pytest.config.Config._getconftest_pathlist`)
fn certainly_ignored<'db>(
    db: &'db dyn Db,
    module: ProgramFile<'db>,
    path: &SystemPath,
    configuration: &PytestConfiguration<'db>,
    invocation: &SystemPath,
) -> bool {
    let conftests = searched_conftests(db, module);
    // the entry of each name the nearest `conftest.py` that binds it, at or above `directory`,
    // gives, or `None` when that is not known: one every session loads, binding the name to a list
    // written out
    let nearest = |directory: &SystemPath, name: &str| -> Option<(SystemPathBuf, Vec<String>)> {
        for (conftest, loaded) in conftests.iter().copied() {
            let conftest_directory = conftest.file(db).path(db).as_system_path()?.parent()?;
            if !directory.starts_with(conftest_directory) {
                continue;
            }
            if !binds_symbol(db, conftest, name) {
                continue;
            }
            if !loaded {
                return None;
            }
            return Some((
                conftest_directory.to_path_buf(),
                literal_paths(db, conftest, name)?,
            ));
        }
        Some((SystemPathBuf::default(), Vec::new()))
    };
    // each path pytest checks as it looks for the module, below `invocation`
    let mut checked: Vec<&SystemPath> = path
        .ancestors()
        .take_while(|ancestor| *ancestor != invocation && ancestor.starts_with(invocation))
        .collect();
    checked.reverse();
    for entry in checked {
        let Some(directory) = entry.parent() else {
            continue;
        };
        if let Some((base, listed)) = nearest(directory, "collect_ignore")
            && listed
                .iter()
                .any(|listed| base.join(listed).as_path() == entry)
        {
            return true;
        }
        if let Some((base, globs)) = nearest(directory, "collect_ignore_glob")
            && globs
                .iter()
                .any(|glob| fnmatch(entry.as_str(), base.join(glob).as_str()))
        {
            return true;
        }
    }
    let ConfiguredControls::Read(controls) = configuration.controls else {
        return false;
    };
    let names = |left_out: &SystemPath| path.starts_with(left_out);
    let matches_glob = |glob: &SystemPath| {
        path.ancestors()
            .any(|ancestor| fnmatch(ancestor.as_str(), glob.as_str()))
    };
    controls
        .left_out
        .iter()
        .flatten()
        .any(|left_out| match left_out {
            LeftOut::Path(entry) => names(&invocation.join(&**entry)),
            LeftOut::Glob(glob) => matches_glob(&invocation.join(&**glob)),
            LeftOut::NodeId(_) => false,
        })
}

/// the directories a run from `directory` looks in for `testpaths`: each directory it gives that
/// exists, the directory of each file it gives, and `directory` itself for a `glob` pattern, or
/// when it gives none that exists, as pytest then looks in the directory it is run from
fn testpath_starts(
    db: &dyn Db,
    directory: &SystemPath,
    testpaths: &[String],
) -> Vec<SystemPathBuf> {
    let mut starts = Vec::new();
    for testpath in testpaths {
        let path = directory.join(testpath);
        if is_glob(testpath) {
            starts.push(directory.to_path_buf());
        } else if system_path_to_directory(db, &path).is_ok() {
            starts.push(path);
        } else if system_path_to_file(db, &path).is_ok()
            && let Some(parent) = path.parent()
        {
            starts.push(parent.to_path_buf());
        }
    }
    if starts.is_empty() {
        starts.push(directory.to_path_buf());
    }
    starts
}

/// whether `path` is a `glob` pattern, as `glob.iglob` reads one
fn is_glob(path: &str) -> bool {
    path.contains(['*', '?', '['])
}

/// whether a run from `directory` given the paths `paths`, a `testpaths` value or the positional
/// arguments of `addopts`, looks in `module`, `None` when that is not known: a path given names it
/// or a directory it is in, or a `glob` pattern given matches one of those. when nothing given
/// exists, the run looks in `directory`, which a pattern that matches nothing may leave it to
fn run_selects(
    db: &dyn Db,
    directory: &SystemPath,
    paths: &[String],
    module: &SystemPath,
) -> Option<bool> {
    if paths.is_empty() {
        return Some(true);
    }
    let mut any_exists = false;
    let mut may_match_nothing = false;
    for given in paths {
        // a node id names the module it is in
        let given = given.split("::").next().unwrap_or(given);
        if is_glob(given) {
            let Ok(relative) = module.strip_prefix(directory) else {
                may_match_nothing = true;
                continue;
            };
            let pattern: Vec<&str> = given.split('/').filter(|part| !part.is_empty()).collect();
            let components: Vec<&str> = relative.components().map(|part| part.as_str()).collect();
            if (0..=components.len()).any(|end| glob_matches(&pattern, &components[..end])) {
                return Some(true);
            }
            may_match_nothing = true;
        } else {
            let path = directory.join(given);
            if module.starts_with(&path) {
                return Some(true);
            }
            any_exists |= system_path_to_directory(db, &path).is_ok()
                || system_path_to_file(db, &path).is_ok();
        }
    }
    if any_exists {
        Some(false)
    } else if may_match_nothing {
        None
    } else {
        // nothing given exists, so the run looks in `directory`
        Some(module.starts_with(directory))
    }
}

/// whether the path components `path` match the `glob` pattern components `pattern`, as
/// `glob.iglob(..., recursive=True)` matches them: `**` matches any number of components, and any
/// other component as `fnmatch` does within one
fn glob_matches(pattern: &[&str], path: &[&str]) -> bool {
    match pattern.split_first() {
        None => path.is_empty(),
        Some((&"**", rest)) => (0..=path.len()).any(|skip| glob_matches(rest, &path[skip..])),
        Some((first, rest)) => path.split_first().is_some_and(|(component, path_rest)| {
            fnmatch(component, first) && glob_matches(rest, path_rest)
        }),
    }
}

/// the files pytest collects below a directory
#[derive(Debug, Default, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
struct CollectedFiles<'db> {
    /// the modules it collects tests from
    test_modules: Box<[ProgramFile<'db>]>,
    /// the `conftest.py` files of the directories it looks in
    conftests: Box<[ProgramFile<'db>]>,
}

/// the files pytest collects below `directory`, at any depth, leaving out the directories pytest
/// does not look in: a virtual environment, and those `norecursedirs` names, as
/// `_pytest.pathlib.fnmatch_ex` matches them. with `norecursedirs` not known, only the virtual
/// environments are left out
fn collected_files<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
    directory: File,
    norecursedirs: Option<Patterns>,
) -> &'db CollectedFiles<'db> {
    super::project::assert_outside_home("pytest::nodes::collected_files");
    collected_files_query(db, program, directory, norecursedirs)
}

/// see [`collected_files`]
#[allow(
    clippy::needless_pass_by_value,
    reason = "Salsa requires owned query keys, and lint expectations cannot observe diagnostics from the generated function"
)]
#[salsa::tracked(returns(ref), heap_size = ruff_memory_usage::heap_size)]
fn collected_files_query<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
    directory: File,
    norecursedirs: Option<Patterns>,
) -> CollectedFiles<'db> {
    let mut modules = Vec::new();
    let mut conftests = Vec::new();
    let FilePath::System(path) = directory.path(db) else {
        return CollectedFiles::default();
    };
    let Ok(listing) = directory_listing(db, path) else {
        return CollectedFiles::default();
    };
    for (name, _) in listing.iter() {
        let child = path.join(name);
        if listing.entry_is_directory(db, path, name) {
            if name == "__pycache__"
                || norecursedirs
                    .as_deref()
                    .is_some_and(|patterns| is_not_recursed_into(&child, patterns))
                || is_virtual_environment(db, &child)
            {
                continue;
            }
            let Ok(subdirectory) = system_path_to_directory(db, &child) else {
                continue;
            };
            let below = collected_files(db, program, subdirectory, norecursedirs.clone());
            modules.extend(below.test_modules.iter().copied());
            conftests.extend(below.conftests.iter().copied());
        } else if child
            .extension()
            .is_some_and(|extension| COLLECTED_EXTENSIONS.contains(&extension))
            && let Ok(file) = system_path_to_file(db, &child)
        {
            let file = ProgramFile::new(db, file, program);
            if child.file_stem() == Some("conftest") {
                conftests.push(file);
            }
            if is_pytest_test_file(db, file) {
                modules.push(file);
            }
        }
    }
    CollectedFiles {
        test_modules: modules.into_boxed_slice(),
        conftests: conftests.into_boxed_slice(),
    }
}

/// whether the directory at `path` is a virtual environment pytest does not collect from, as
/// `_pytest.main._in_venv` tells one: it holds a `pyvenv.cfg`, or a conda environment's
/// `conda-meta/history`
fn is_virtual_environment(db: &dyn Db, path: &SystemPath) -> bool {
    directory_listing(db, path).is_ok_and(|listing| listing.file_type("pyvenv.cfg").is_some())
        || directory_listing(db, &path.join("conda-meta"))
            .is_ok_and(|listing| listing.file_type("history").is_some())
}

/// whether pytest leaves out the directory at `path` when it looks for tests, by the patterns of
/// its `norecursedirs`: one with no `/` matches the directory's name, any other its whole path
fn is_not_recursed_into(path: &SystemPath, patterns: &[Box<str>]) -> bool {
    patterns.iter().any(|pattern| {
        if pattern.contains('/') {
            if path.is_absolute() && !pattern.starts_with('/') {
                fnmatch(path.as_str(), &format!("*/{pattern}"))
            } else {
                fnmatch(path.as_str(), pattern)
            }
        } else {
            path.file_name().is_some_and(|name| fnmatch(name, pattern))
        }
    })
}

/// the nodes pytest may collect the test `test` declares under: where it is declared, and every
/// other node of the project that collects it, each with whether pytest's default run certainly
/// collects it there and sets its fixtures up
///
/// a node it is collected under only maybe gives its requests their types, but a request that fails
/// there is never reported: the binding that would give pytest the test there may not, the run may
/// leave the module out, or the test may be skipped before its fixtures are set up. so is the node
/// where it is declared when the project's walk does not collect it there
pub(super) fn test_nodes<'db>(
    db: &'db dyn Db,
    test: Definition<'db>,
) -> &'db [(CollectionNode<'db>, bool)] {
    super::project::assert_outside_home("pytest::nodes::test_nodes");
    test_nodes_query(db, test)
}

/// see [`test_nodes`]
#[salsa::tracked(
    returns(deref),
    cycle_initial = |db, _, _, test: Definition<'db>| Box::new([(home_node(db, test), false)]),
    heap_size = ruff_memory_usage::heap_size,
)]
fn test_nodes_query<'db>(
    db: &'db dyn Db,
    test: Definition<'db>,
) -> Box<[(CollectionNode<'db>, bool)]> {
    let home = home_node(db, test);
    let project = project_collection(db, test.program_file(db).program(db));
    let collected = project
        .tests
        .get(&test)
        .map(AsRef::as_ref)
        .unwrap_or_default();
    let home_certain = collected
        .iter()
        .any(|(node, certain)| *node == home && *certain);
    std::iter::once((home.clone(), home_certain))
        .chain(collected.iter().filter(|(node, _)| *node != home).cloned())
        .collect()
}

/// the nodes a run of pytest with no path given may collect the test `test` declares under, each
/// with whether it certainly collects it there. unlike [`test_nodes`], the node where the test is
/// written is among them only where pytest collects it there
pub(super) fn collecting_nodes<'db>(
    db: &'db dyn Db,
    test: Definition<'db>,
) -> &'db [(CollectionNode<'db>, bool)] {
    project_collection(db, test.program_file(db).program(db))
        .tests
        .get(&test)
        .map(AsRef::as_ref)
        .unwrap_or_default()
}

/// every test pytest may collect under a node that sees the fixture `fixture` declares and whose
/// tests may use it (see [`fixture_nodes`]), with the node and whether the fixtures the node's
/// tests may use are bounded (see [`node_fixtures`]), so that the fixture is among them
pub(super) fn fixture_items<'db>(
    db: &'db dyn Db,
    fixture: Definition<'db>,
) -> Vec<(CollectionNode<'db>, Definition<'db>, bool)> {
    let mut items = Vec::new();
    for (module, position) in seeing_nodes(db, fixture) {
        let bounded = match node_fixtures(db, module, position) {
            Some(used) if !used.contains(&fixture) => continue,
            Some(_) => true,
            None => false,
        };
        let Some(node) = module_collection(db, module).nodes.get(position) else {
            continue;
        };
        items.extend(node.tests().map(|test| (node.node.clone(), test, bounded)));
    }
    items
}

/// whether pytest collects the function `definition` where its home does not say it does: a method
/// of a class it does not collect itself, through a class it collects that inherits it (`class
/// TestStatic(Mixin)` collects `Mixin.test_z`), or a function of a module it does not collect,
/// through a test module that imports it (`from shared import *`)
pub(super) fn collected_beyond_home<'db>(db: &'db dyn Db, definition: Definition<'db>) -> bool {
    let file = definition.program_file(db);
    // only a function defined in a class or a module body is read
    if !matches!(
        definition.scope(db).node(db).scope_kind(),
        ScopeKind::Class | ScopeKind::Module
    ) || !matches!(definition.kind(db), DefinitionKind::Function(_))
    {
        return false;
    }
    let program = file.program(db);
    // pytest finds a function under the name it is defined by, or through another binding of it:
    // what neither may collect is never among the project's tests, which leaves every other
    // function independent of the project's collection
    let by_own_name = definition.place(db).as_symbol().is_some_and(|symbol| {
        let name = place_table(db, definition.scope(db)).symbol(symbol).name();
        may_collect_name(db, program, name, NameKind::Function)
    }) || defined_test_flag(db, definition) == TestFlag::Collected;
    if !by_own_name && !aliased_functions(db, program).contains(&definition) {
        return false;
    }
    project_collection(db, program)
        .tests
        .contains_key(&definition)
}

/// whether pytest collects tests under the class `class` itself, the innermost class of a node of
/// one of the project's test modules: `class TestStatic(Mixin)` is, `Mixin` is not
pub(super) fn collects_class<'db>(db: &'db dyn Db, class: Definition<'db>) -> bool {
    let program = class.program_file(db).program(db);
    project_collection(db, program)
        .seeing
        .get(&class)
        .is_some_and(|nodes| {
            nodes.iter().any(|(module, position)| {
                module_collection(db, *module)
                    .nodes
                    .get(*position)
                    .is_some_and(|node| node.node.classes.first() == Some(&class))
            })
        })
}

/// which of pytest's naming conventions a name is checked against
#[derive(Clone, Copy)]
enum NameKind {
    Function,
    Class,
}

/// whether a test module of the project may collect a function or class bound to `name` by its
/// name: one configuration of one of them does
fn may_collect_name<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
    name: &str,
    kind: NameKind,
) -> bool {
    let conventions = project_conventions(db, program);
    match kind {
        NameKind::Function => conventions.may_collect_function_name(name),
        NameKind::Class => conventions.may_collect_class_name(name),
    }
}

/// the conventions of every test module of [`collected_test_modules`], each naming once
fn project_conventions<'db>(db: &'db dyn Db, program: Program<'db>) -> &'db CollectionConventions {
    super::project::assert_outside_home("pytest::nodes::project_conventions");
    project_conventions_query(db, program)
}

/// see [`project_conventions`]
#[salsa::tracked(returns(ref), heap_size = ruff_memory_usage::heap_size)]
fn project_conventions_query<'db>(db: &'db dyn Db, program: Program<'db>) -> CollectionConventions {
    merged_conventions(db, collected_test_modules(db, program).iter().copied())
}

/// the functions a binding other than their own definition may give the project's collection
/// under a name it collects a function by, or under a `__test__` flag: `test_a = Base.helper` in a
/// class pytest collects
///
/// the scopes read are those [`Collector`] may read, by the same rules except that a name is
/// checked against every configuration of the project rather than the collecting module's, and
/// that what may not be there at runtime is not left out. so a function the collection finds this
/// way is among these, and a function neither among these nor collected by its own name is never
/// among the project's tests (see [`collected_beyond_home`])
fn aliased_functions<'db>(db: &'db dyn Db, program: Program<'db>) -> &'db [Definition<'db>] {
    super::project::assert_outside_home("pytest::nodes::aliased_functions");
    aliased_functions_query(db, program)
}

/// see [`aliased_functions`]
#[salsa::tracked(
    returns(deref),
    cycle_initial = |_, _, _, _| Box::default(),
    heap_size = ruff_memory_usage::heap_size,
)]
fn aliased_functions_query<'db>(db: &'db dyn Db, program: Program<'db>) -> Box<[Definition<'db>]> {
    let mut aliased: FxIndexSet<Definition<'db>> = FxIndexSet::default();
    let mut classes: FxHashSet<Definition<'db>> = FxHashSet::default();
    let mut scopes: Vec<ScopeId<'db>> = collected_test_modules(db, program)
        .iter()
        .map(|module| global_scope(db, *module))
        .collect();
    while let Some(scope) = scopes.pop() {
        let table = place_table(db, scope);
        let use_def = use_def_map(db, scope);
        for (symbol, bindings) in use_def.all_end_of_scope_symbol_bindings() {
            let name = table.symbol(symbol).name();
            let resolution = DefinitionResolution::from_bindings(db, bindings);
            let bindings = resolution.definitions();
            let is_function_name = may_collect_name(db, program, name, NameKind::Function)
                || bindings
                    .first()
                    .and_then(|binding| assigned_test_flag(db, binding.scope(db), name))
                    == Some(TestFlag::Collected);
            let is_class_name = may_collect_name(db, program, name, NameKind::Class);
            if !is_function_name
                && !is_class_name
                && !bindings.iter().any(|binding| {
                    matches!(
                        binding.kind(db),
                        DefinitionKind::Class(_) | DefinitionKind::ImportFrom(_)
                    )
                })
            {
                continue;
            }
            for binding in bindings {
                let mut held = Vec::new();
                collected_values(db, *binding, &mut FxHashSet::default(), false, &mut held);
                for (value, _) in held {
                    let class = match value {
                        Collected::Function(function) => {
                            if is_function_name && function != *binding {
                                aliased.insert(function);
                            }
                            continue;
                        }
                        Collected::Class(class) => {
                            (class_collection_kind(db, class, name, CollectionReading::Check)
                                == Some(PytestTestKind::Pytest))
                            .then_some(class)
                        }
                        Collected::Subclass(class) => (is_class_name
                            && class_collection_kind(db, class, name, CollectionReading::Check)
                                != Some(PytestTestKind::StdlibUnittest))
                        .then_some(class),
                    };
                    let Some(class) = class.filter(|class| classes.insert(*class)) else {
                        continue;
                    };
                    let Some(class_type) = original_class_type(db, class) else {
                        continue;
                    };
                    scopes.extend(
                        class_type
                            .iter_mro(db)
                            .filter_map(ClassBase::into_class)
                            .filter(|base| !base.is_object(db))
                            .filter_map(|base| base.static_class_literal_and_specialization(db))
                            .map(|(base, _)| base.body_scope(db)),
                    );
                }
            }
        }
    }
    aliased.into_iter().collect()
}

/// the node the test `test` declares is collected under where it is declared
pub(super) fn home_node<'db>(db: &'db dyn Db, test: Definition<'db>) -> CollectionNode<'db> {
    let _home = super::project::HomeComputation::enter("pytest::nodes::home_node");
    let classes: Box<[Definition<'db>]> = enclosing_classes(db, test).collect();
    CollectionNode {
        module: test.program_file(db),
        bindings: classes.clone(),
        classes,
        open: false,
    }
}

/// the nodes a test that uses the fixture `fixture` declares may be collected under, each with the
/// names the tests collected there may have parametrized directly
///
/// those are the nodes that see the fixture, of which only those whose tests may use it (see
/// [`node_fixtures`]). a node sees a fixture of a class when it is collected under a class whose
/// hierarchy holds it, one of a `conftest.py` when it is in a test module below its directory, and
/// one of a test module when it is in that module, or in a module whose sessions register that
/// module as a plugin, as `pytest_plugins` may. a node of a module that may hold the fixture
/// though it is declared elsewhere sees it too (see [`super::requesters`]). a fixture of any other
/// module is a plugin's, which any node may see
///
/// a fixture no test uses is never called, so what it is given cannot be wrong. it is looked up
/// for every node that sees it, as for a test that may come to use it, or from where it is
/// declared when no node sees it
pub(super) fn fixture_nodes<'db>(
    db: &'db dyn Db,
    fixture: Definition<'db>,
) -> &'db [(CollectionNode<'db>, DirectNames)] {
    super::project::assert_outside_home("pytest::nodes::fixture_nodes");
    fixture_nodes_query(db, fixture)
}

/// see [`fixture_nodes`]
#[salsa::tracked(
    returns(deref),
    cycle_initial = |_, _, _, _| Box::default(),
    heap_size = ruff_memory_usage::heap_size,
)]
fn fixture_nodes_query<'db>(
    db: &'db dyn Db,
    fixture: Definition<'db>,
) -> Box<[(CollectionNode<'db>, DirectNames)]> {
    let seeing = seeing_nodes(db, fixture);
    let using: Vec<(ProgramFile<'db>, usize)> = seeing
        .iter()
        .copied()
        .filter(|(module, position)| {
            node_fixtures(db, *module, *position).is_none_or(|used| used.contains(&fixture))
        })
        .collect();
    let nodes = if using.is_empty() {
        seeing.into_iter().collect()
    } else {
        using
    };
    nodes
        .into_iter()
        .filter_map(|(module, position)| {
            let node = module_collection(db, module).nodes.get(position)?;
            Some((
                node.node.clone(),
                node_direct_names(db, module, position).clone(),
            ))
        })
        .collect()
}

/// whether a test of a node that sees the fixture `fixture` declares may use it, which pytest sets
/// it up for (see [`fixture_nodes`])
pub(super) fn fixture_may_be_used<'db>(db: &'db dyn Db, fixture: Definition<'db>) -> bool {
    seeing_nodes(db, fixture)
        .into_iter()
        .any(|(module, position)| {
            node_fixtures(db, module, position).is_none_or(|used| used.contains(&fixture))
        })
}

/// every node that sees the fixture `fixture` declares, whether or not a fixture of the same name
/// nearer its tests shadows it there (see [`fixture_nodes`])
pub(super) fn nodes_seeing<'db>(
    db: &'db dyn Db,
    fixture: Definition<'db>,
) -> Vec<CollectionNode<'db>> {
    seeing_nodes(db, fixture)
        .into_iter()
        .filter_map(|(module, position)| {
            Some(
                module_collection(db, module)
                    .nodes
                    .get(position)?
                    .node
                    .clone(),
            )
        })
        .collect()
}

/// the nodes that see the fixture `fixture` declares, each as its module and its position among the
/// module's nodes (see [`fixture_nodes`])
fn seeing_nodes<'db>(
    db: &'db dyn Db,
    fixture: Definition<'db>,
) -> FxIndexSet<(ProgramFile<'db>, usize)> {
    let file = fixture.program_file(db);
    let program = file.program(db);
    let project = project_collection(db, program);
    let mut seeing: FxIndexSet<(ProgramFile<'db>, usize)> = FxIndexSet::default();

    if let Some(class) = enclosing_classes(db, fixture).next() {
        seeing.extend(project.seeing.get(&class).into_iter().flatten().copied());
    } else {
        let path = file.file(db).path(db).as_system_path();
        let conftest_directory = path
            .filter(|path| path.file_stem().is_some_and(|stem| stem == "conftest"))
            .and_then(|path| path.parent());
        let is_test_module = is_pytest_test_file(db, file);
        for module in &project.modules {
            let sees = match conftest_directory {
                Some(directory) => module
                    .file(db)
                    .path(db)
                    .as_system_path()
                    .is_some_and(|module| module.starts_with(directory)),
                None => {
                    !is_test_module
                        || *module == file
                        || test_module_plugins(db, program)
                            .get(&file)
                            .is_some_and(|registering| registering.contains(module))
                }
            };
            if sees {
                seeing.extend(
                    (0..module_collection(db, *module).nodes.len())
                        .map(|position| (*module, position)),
                );
            }
        }
    }
    for holder in super::requesters::modules_holding(db, fixture) {
        seeing.extend(
            (0..module_collection(db, holder).nodes.len()).map(|position| (holder, position)),
        );
    }
    seeing
}

/// for each test module a session of another test module registers as a plugin, the modules whose
/// sessions do
fn test_module_plugins<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
) -> &'db FxHashMap<ProgramFile<'db>, Box<[ProgramFile<'db>]>> {
    super::project::assert_outside_home("pytest::nodes::test_module_plugins");
    test_module_plugins_query(db, program)
}

/// see [`test_module_plugins`]
#[salsa::tracked(returns(ref), heap_size = ruff_memory_usage::heap_size)]
fn test_module_plugins_query<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
) -> FxHashMap<ProgramFile<'db>, Box<[ProgramFile<'db>]>> {
    let project = project_collection(db, program);
    let mut registering: FxHashMap<ProgramFile<'db>, FxIndexSet<ProgramFile<'db>>> =
        FxHashMap::default();
    for module in &project.modules {
        for plugin in session_plugins(db, *module)
            .iter()
            .flat_map(|session| session.files(db))
        {
            if plugin != *module && is_pytest_test_file(db, plugin) {
                registering.entry(plugin).or_default().insert(*module);
            }
        }
    }
    let mut registering: FxHashMap<ProgramFile<'db>, Box<[ProgramFile<'db>]>> = registering
        .into_iter()
        .map(|(plugin, modules)| (plugin, modules.into_iter().collect()))
        .collect();
    registering.shrink_to_fit();
    registering
}

/// the scopes whose fixtures serve a test collected from `module` under `classes`: the classes of
/// their hierarchies the checker can see, the module, its conftests and the plugins of its sessions,
/// or `None` when a class is not known
fn node_scopes<'db>(
    db: &'db dyn Db,
    module: ProgramFile<'db>,
    classes: &[Definition<'db>],
    conftests: &[ProgramFile<'db>],
    sessions: &[SessionPlugins<'db>],
) -> Option<Vec<ScopeId<'db>>> {
    let mut scopes = Vec::new();
    for class in classes {
        scopes.extend(FixtureSearchScope::Class(original_class_type(db, *class)?).scopes(db));
    }
    scopes.push(global_scope(db, module));
    scopes.extend(conftests.iter().map(|conftest| global_scope(db, *conftest)));
    for plugin in sessions.iter().flat_map(SessionPlugins::groups).flatten() {
        for scope in plugin.search_scope(db).scopes(db) {
            if !scopes.contains(&scope) {
                scopes.push(scope);
            }
        }
    }
    Some(scopes)
}

/// the names of the autouse fixtures that serve every test of `module`: its own, its conftests'
/// and the plugins', or `None` when one of them may hold an autouse fixture that is not read
fn module_autouse_names<'db>(db: &'db dyn Db, module: ProgramFile<'db>) -> Option<&'db [Name]> {
    super::project::assert_outside_home("pytest::nodes::module_autouse_names");
    module_autouse_names_query(db, module)
}

/// see [`module_autouse_names`]
#[salsa::tracked(
    returns(as_deref),
    cycle_initial = |_, _, _, _| None,
    heap_size = ruff_memory_usage::heap_size,
)]
fn module_autouse_names_query<'db>(
    db: &'db dyn Db,
    module: ProgramFile<'db>,
) -> Option<Box<[Name]>> {
    let mut scopes = vec![FixtureSearchScope::Scope(global_scope(db, module))];
    for (conftest, _) in searched_conftests(db, module).iter().copied() {
        scopes.push(FixtureSearchScope::Scope(global_scope(db, conftest)));
    }
    for plugin in session_plugins(db, module)
        .iter()
        .flat_map(SessionPlugins::groups)
        .flatten()
    {
        let scope = plugin.search_scope(db);
        if !scopes.contains(&scope) {
            scopes.push(scope);
        }
    }
    let mut names = Vec::new();
    for scope in scopes {
        names.extend(autouse_fixtures(db, scope)?);
    }
    Some(names.into_boxed_slice())
}

/// the fixtures the tests collected under the node at `position` among the nodes of `module` may
/// use, or `None` when they cannot be bounded
///
/// a test uses the fixtures of the names it asks for, of its `usefixtures` marks, of the
/// configuration's `usefixtures` option and of the autouse fixtures that serve it, then every
/// fixture those ask for in turn, each looked up for the test (`getfixtureclosure`). here every parameter of a test or a fixture is taken to be asked for,
/// whichever decorators stand between, and a name a mark or a hook may parametrize directly is still
/// looked up among the fixtures, so these are all the fixtures the tests may use. as in
/// [`super::closure`], a hook that may make the test's item leaves them unbounded, and so does a
/// test or fixture that asks for `request`, through which it may ask for any fixture
fn node_fixtures<'db>(
    db: &'db dyn Db,
    module: ProgramFile<'db>,
    position: usize,
) -> Option<&'db FxHashSet<Definition<'db>>> {
    super::project::assert_outside_home("pytest::nodes::node_fixtures");
    node_fixtures_query(db, module, position)
}

/// see [`node_fixtures`]
#[salsa::tracked(
    returns(as_ref),
    cycle_initial = |_, _, _, _, _| None,
    heap_size = ruff_memory_usage::heap_size,
)]
fn node_fixtures_query<'db>(
    db: &'db dyn Db,
    module: ProgramFile<'db>,
    position: usize,
) -> Option<FxHashSet<Definition<'db>>> {
    let node = module_collection(db, module).nodes.get(position)?;
    // a class that is not seen may give the tests any fixture
    if node.node.open {
        return None;
    }
    let classes = &*node.node.classes;
    let env = ProgramEnvironment::from_file(module);
    let conftests: Vec<ProgramFile<'db>> = searched_conftests(db, module)
        .iter()
        .map(|(conftest, _)| *conftest)
        .collect();
    let sessions = session_plugins(db, module);
    if sessions
        .iter()
        .any(|session| session.unreadable().is_some())
        || conftests
            .iter()
            .any(|conftest| implements_hook(db, PluginScope::Module(*conftest), ITEM_HOOK))
    {
        return None;
    }

    let mut names: Vec<Name> = Vec::new();
    for session in sessions {
        let hooks = session.item_hooks();
        if hooks.other {
            return None;
        }
        if hooks.anyio {
            names.push(Name::new_static(ANYIO_BACKEND));
        }
        names.extend(session.usefixtures()?.iter().cloned());
    }

    // a base that is not known holds only what cannot be seen
    let visible: Vec<Definition<'db>> = classes
        .iter()
        .flat_map(|class| visible_hierarchy(db, *class))
        .collect();
    names.extend(module_autouse_names(db, module)?.iter().cloned());

    for class in visible {
        let DefinitionKind::Class(class_ref) = class.kind(db) else {
            return None;
        };
        let parsed = parsed_module(db, class.python_file(db)).load(db);
        let class_node = class_ref.node(&parsed);
        for decorator in &class_node.decorator_list {
            names.extend(mark_usefixtures(db, &env, class, &decorator.expression).names()?);
        }
        let body = semantic_index(db, class.program_file(db))
            .node_scope(NodeWithScopeRef::Class(class_node))
            .to_scope_id(db, class.program_file(db));
        names.extend(scope_autouse_fixtures(db, body)?.iter().cloned());
        names.extend(pytestmark_usefixtures(db, &env, body)?);
    }
    names.extend(pytestmark_usefixtures(db, &env, global_scope(db, module))?);

    let mut effects: Vec<HookEffects> = std::iter::once(module)
        .chain(conftests.iter().copied())
        .chain(sessions.iter().flat_map(|session| session.files(db)))
        .filter_map(|module| module_hook_effects(db, module).clone())
        .collect();
    if let Some(class) = classes.first() {
        effects.extend(class_hook_effects(db, original_class_type(db, *class)?));
    }
    for effect in effects {
        match effect.added {
            AddedFixtureNames::Names(added) => names.extend(added),
            AddedFixtureNames::Any => return None,
        }
    }

    for (test, _) in &node.tests {
        let DefinitionKind::Function(function) = test.kind(db) else {
            return None;
        };
        if decorators_may_mark(db, *test) {
            return None;
        }
        let parsed = parsed_module(db, test.python_file(db)).load(db);
        let function = function.node(&parsed);
        names.extend(
            function
                .parameters
                .iter()
                .map(|parameter| parameter.name().id.clone()),
        );
        for decorator in &function.decorator_list {
            match mark_usefixtures(db, &env, *test, &decorator.expression) {
                MarkUses::Names(used) => names.extend(used),
                MarkUses::NotAMark => {}
                MarkUses::Unread => return None,
            }
        }
    }

    // every fixture of a name any scope of the node exposes is taken, whichever pytest finds, so
    // that reading them infers no fixture, whose body may ask what the tests of this very node use
    let scopes = node_scopes(db, module, classes, &conftests, sessions)?;
    let mut used: FxHashSet<Definition<'db>> = FxHashSet::default();
    let mut seen: FxHashSet<Name> = FxHashSet::default();
    while let Some(name) = names.pop() {
        if !seen.insert(name.clone()) {
            continue;
        }
        // `request.getfixturevalue` may look up a fixture of any name for the test
        if name == "request" {
            return None;
        }
        for scope in &scopes {
            if unread_fixtures(db, *scope).may_expose(&name) {
                return None;
            }
            for fixture in fixtures_by_name(db, *scope)
                .get(&name)
                .into_iter()
                .flatten()
            {
                if used.insert(*fixture) {
                    names.extend(declared_parameter_names(db, *fixture)?);
                }
            }
        }
    }
    used.shrink_to_fit();
    Some(used)
}

/// the fixtures `scope` exposes, by the name each is exposed under (see
/// [`fixture_name_candidates`])
#[salsa::tracked(returns(ref), heap_size = ruff_memory_usage::heap_size)]
fn fixtures_by_name<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
) -> FxHashMap<Name, Box<[Definition<'db>]>> {
    let _home = super::project::HomeComputation::enter("pytest::nodes::fixtures_by_name");
    let mut fixtures: FxHashMap<Name, Vec<Definition<'db>>> = FxHashMap::default();
    for exposure in fixture_name_candidates(db, scope)
        .iter()
        .flat_map(|candidate| &*candidate.exposures)
    {
        let named = fixtures.entry(exposure.name().clone()).or_default();
        if !named.contains(&exposure.fixture()) {
            named.push(exposure.fixture());
        }
    }
    let mut fixtures: FxHashMap<Name, Box<[Definition<'db>]>> = fixtures
        .into_iter()
        .map(|(name, named)| (name, named.into_boxed_slice()))
        .collect();
    fixtures.shrink_to_fit();
    fixtures
}
