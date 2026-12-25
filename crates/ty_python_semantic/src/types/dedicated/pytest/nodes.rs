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
use ruff_text_size::{Ranged, TextRange};
use rustc_hash::{FxHashMap, FxHashSet};
use ty_module_resolver::{
    ImportingFile, KnownModule, ModuleName, file_to_module, resolve_module, resolve_real_module,
    resolve_real_module_confident,
};
use ty_python_core::definition::{
    Definition, DefinitionKind, DefinitionState, ParameterDefinitionNodeKind,
};

use ty_python_core::scope::{NodeWithScopeRef, ScopeId, ScopeKind};
use ty_python_core::{
    BindingWithConstraintsIterator, Program, ProgramFile, global_scope, place_table,
    semantic_index, use_def_map,
};

use super::applied::{AppliedMarks, decorator_applied, pytestmark_applied, scope_applied};
use super::arguments::decorators_may_mark;
use super::closure::{ANYIO_BACKEND, MarkUses, mark_usefixtures, pytestmark_usefixtures};
use super::collection::{
    CollectionConventions, CollectionReading, NamingOption, NamingPatterns, NamingSite,
    NamingWidening, PytestTestKind, TestFlag, UnreadNaming, UnreadNamingWrite, assigned_test_flag,
    class_collection_kind, class_collection_kind_named, collection_conventions, defined_test_flag,
    fnmatch, is_excluded_test_function, is_pytest_test_file, merged_conventions,
    sets_falsy_test_flag,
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
    AsyncioItems, ITEM_HOOK, PluginScope, SessionPlugins, binds_surely, binds_symbol,
    implements_hook, is_hookimpl_marker, is_instance_of, module_class, module_hook_definitions,
    pluggy_class, session_plugins, specnamed_hooks,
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

impl<'db> CollectionNode<'db> {
    /// the scopes a test of the node finds fixtures in, before those of the plugins: its classes,
    /// its module and its conftests
    pub(super) fn fixture_scopes(
        &self,
        db: &'db dyn Db,
    ) -> impl Iterator<Item = FixtureSearchScope<'db>> {
        self.classes
            .iter()
            .filter_map(move |class| original_class_type(db, *class))
            .map(FixtureSearchScope::Class)
            .chain(
                std::iter::once(self.module)
                    .chain(
                        searched_conftests(db, self.module)
                            .iter()
                            .map(|(conftest, _)| *conftest),
                    )
                    .map(move |module| FixtureSearchScope::Scope(global_scope(db, module))),
            )
    }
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
    if !is_pytest_test_file(db, file) && !is_widened_test_file(db, file) {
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
    if is_pytest_test_file(db, file) || is_widened_test_file(db, file) {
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
        // a name a hook may add a pattern for is collected only maybe
        let is_function_name = conventions.collects_function_name(name);
        let widened_function =
            !is_function_name && widened_name(db, self.module, name, NameKind::Function);
        let is_class_name = conventions.collects_class_name(name);
        let widened_class = !is_class_name && widened_name(db, self.module, name, NameKind::Class);
        let assigned_flag = bindings
            .first()
            .and_then(|binding| assigned_test_flag(db, binding.scope(db), name));
        // a value whose `__test__` is `True` is collected whatever its name: a function flagged
        // here or where it is defined, or a class
        if !is_function_name
            && !widened_function
            && !is_class_name
            && !widened_class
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
                    let (collected, certain) =
                        match assigned_flag.unwrap_or_else(|| defined_test_flag(db, function)) {
                            TestFlag::Collected => (true, certain),
                            TestFlag::LeftOut => (false, certain),
                            TestFlag::ByName => (
                                is_function_name || widened_function,
                                certain && is_function_name,
                            ),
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
                        && class_collection_kind_named(
                            db,
                            class,
                            is_class_name || widened_class,
                            CollectionReading::Check,
                        ) == Some(PytestTestKind::Pytest)
                    {
                        // a class whose `__test__` is `True` itself is collected whatever its name
                        let certain = certain
                            && (is_class_name
                                || class_collection_kind_named(
                                    db,
                                    class,
                                    false,
                                    CollectionReading::Check,
                                )
                                .is_some());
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
                        && (is_class_name || widened_class)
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
        let module_certain = is_pytest_test_file(db, *module)
            && configurations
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
/// roots, in the order it finds them (see [`walks`]): those the configuration names (see
/// [`configured_test_modules`]), and after them, of the other modules a walk finds, those a hook
/// may name by a pattern it adds to `python_files` (see [`naming_widening`])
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
    let configured = configured_test_modules(db, program);
    if naming_widening(db, program).patterns.files.is_empty() {
        return configured.into();
    }
    let mut modules: FxIndexSet<ProgramFile<'db>> = configured.iter().copied().collect();
    walked_files(db, program, WalkedTree::Source, |files| {
        modules.extend(
            files
                .others
                .iter()
                .copied()
                .filter(|file| is_widened_test_file(db, *file)),
        );
    });
    modules.into_iter().collect()
}

/// the test modules a run of pytest with no path given finds below the project's first-party
/// roots by the `python_files` of the configuration, in the order it finds them (see [`walks`])
fn configured_test_modules<'db>(db: &'db dyn Db, program: Program<'db>) -> &'db [ProgramFile<'db>] {
    super::project::assert_outside_home("pytest::nodes::configured_test_modules");
    configured_test_modules_query(db, program)
}

/// see [`configured_test_modules`]
#[salsa::tracked(returns(deref), heap_size = ruff_memory_usage::heap_size)]
fn configured_test_modules_query<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
) -> Box<[ProgramFile<'db>]> {
    let mut modules: FxIndexSet<ProgramFile<'db>> = FxIndexSet::default();
    walked_files(db, program, WalkedTree::Whole, |files| {
        modules.extend(files.test_modules.iter().copied());
    });
    modules.into_iter().collect()
}

/// hands `found` what each walk of a run of pytest with no path given finds in `tree` below the
/// project's first-party roots (see [`walks`] and [`collected_files`])
fn walked_files<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
    tree: WalkedTree,
    mut found: impl FnMut(&CollectedFiles<'db>),
) {
    for root in program.search_paths(db).first_party_roots() {
        for (start, norecursedirs) in walks(db, program, root) {
            if tree == WalkedTree::Source && db.is_excluded_directory(&start) {
                continue;
            }
            let Ok(start) = system_path_to_directory(db, &start) else {
                continue;
            };
            found(collected_files(db, program, start, norecursedirs, tree));
        }
    }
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
    walked_files(db, program, WalkedTree::Whole, |files| {
        conftests.extend(files.conftests.iter().copied());
    });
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
    scopes: Vec<PluginScope<'db>>,
) -> Option<Vec<PluginScope<'db>>> {
    let (scopes, unread) = with_registered_and_unread(db, scopes, Registering::Any);
    unread.is_empty().then_some(scopes)
}

/// which of the hooks of a plugin the plugins it registers are read from
#[derive(Clone, Copy)]
enum Registering {
    /// any hook
    Any,
    /// the hooks pytest calls as it registers the plugin, which it calls before it collects the
    /// tests the plugin sees (see [`PRE_COLLECTION_HOOKS`])
    BeforeCollection,
}

/// `scopes` with the plugins the modules among them register while pytest runs that are read
/// (see [`runtime_registrations`]), in the hooks `registering` says, and the registrations that
/// are not read where they are made: where each module that registers one that is not read first
/// does, and, for the hooks pytest calls before it collects, where a plugin whose hooks add a
/// pattern may not be registered on every run, which is not among those returned
fn with_registered_and_unread<'db>(
    db: &'db dyn Db,
    mut scopes: Vec<PluginScope<'db>>,
    registering: Registering,
) -> (Vec<PluginScope<'db>>, Vec<UnreadNamingWrite<'db>>) {
    let mut unread: Vec<UnreadNamingWrite<'db>> = Vec::new();
    let mut uncertain = Vec::new();
    let mut index = 0;
    while let Some(scope) = scopes.get(index).copied() {
        index += 1;
        let PluginScope::Module(file) = scope else {
            continue;
        };
        let registrations = match registering {
            Registering::Any => &runtime_registrations(db, file).any,
            Registering::BeforeCollection => &runtime_registrations(db, file).before_collection,
        };
        if let Some(RegistrationSite { file, range }) = registrations.unreadable
            && !unread
                .iter()
                .any(|write| write.file == file && write.range == range)
        {
            unread.push(UnreadNamingWrite {
                file,
                range,
                unread: UnreadNaming::Plugin,
            });
        }
        for class in &registrations.classes {
            if let Registering::BeforeCollection = registering
                && let Some(site) = registrations.uncertain_site(*class)
            {
                uncertain.push((*class, site));
                continue;
            }
            let class = PluginScope::Class(*class);
            if !scopes.contains(&class) {
                scopes.push(class);
            }
        }
    }
    for (class, RegistrationSite { file, range }) in uncertain {
        let scope = PluginScope::Class(class);
        if !scopes.contains(&scope)
            && scope_hooks_naming(db, scope)
                .written_sites()
                .next()
                .is_some()
            && !unread
                .iter()
                .any(|write| write.file == file && write.range == range)
        {
            unread.push(UnreadNamingWrite {
                file,
                range,
                unread: UnreadNaming::Registration,
            });
        }
    }
    (scopes, unread)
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
        if !is_pytests_own_scope(db, *scope) && !scopes.contains(scope) {
            scopes.push(*scope);
        }
    }
    scopes
}

/// whether `scope` is one of pytest's own plugins, a module of the `_pytest` package
fn is_pytests_own_scope<'db>(db: &'db dyn Db, scope: PluginScope<'db>) -> bool {
    match scope {
        PluginScope::Module(file) => file_to_module(db, file.resolver_file(db))
            .is_some_and(|plugin| plugin.name(db).first_component() == "_pytest"),
        PluginScope::Class(_) => false,
    }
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
/// may change the options that select tests (see [`function_option_writes`]), and a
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
                    function_option_writes(
                        db,
                        *definition,
                        spec,
                        ConfigurationParameters::default(),
                    )
                    .selection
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

/// what calling a hook may write to the configuration pytest collects and selects tests by
#[derive(Debug, Clone, Default, Eq, PartialEq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct OptionWrites<'db> {
    /// whether it may change the options that select tests (see [`function_option_writes`])
    selection: bool,
    /// what it may add to the options pytest names tests by
    naming: NamingWidening<'db>,
}

/// the string literals a value of `ty` may be, `None` where it may be another string
fn string_literals<'db>(db: &'db dyn Db, ty: Type<'db>) -> Option<Vec<&'db str>> {
    if let Some(literal) = ty.as_string_literal() {
        return Some(vec![literal.value(db)]);
    }
    let union = ty.as_union()?;
    union
        .elements(db)
        .iter()
        .map(|element| element.as_string_literal().map(|literal| literal.value(db)))
        .collect()
}

/// what calling the hook the function `function` defines may write to the configuration (see
/// [`OptionWrites`]). the hook's parameters hold what its specification, `spec`, says. a function
/// with no source to read may change the options that select tests, and adds nothing that is read
/// to the naming options
///
/// it may change the options that select tests where its body writes one of
/// [`SELECTION_OPTIONS`] of an `argparse` namespace, as `config.option.markexpr = ...` does, or
/// an attribute pytest's `Config` has, such as `option` itself, or one of either whose name is not
/// a literal through `setattr` or `delattr`, or hands one to `vars`. an attribute `Config` does not
/// have, such as `config._started`, and an option a plugin adds, which pytest's own selection does
/// not read, change nothing: a hook that reads one is read itself
///
/// pytest reads its naming options, `python_files`, `python_classes` and `python_functions`, from
/// the list `Config.getini` caches for each, as it collects each module, class and function, and
/// `Config.addinivalue_line` appends to that list. so a hook adds to one through a call of
/// `addinivalue_line` on what may be the configuration, or unbound on `Config`, the pattern its
/// line names, for each literal its arguments may be. these are writes that are not read (see
/// [`UnreadNamingWrite`]):
///
/// - a call of `addinivalue_line` whose option or line may be another string
/// - the list `getini` returns for a naming option, or for one that is not a literal, where it is
///   handed to other code: not only tested, compared with literals, iterated over, indexed or
///   formatted into an f-string
/// - either method read other than to call it, of what may be the configuration, through
///   `getattr` given a literal of its name among them, or `getattr` of what is the configuration
///   by its type given a name that may be one of them
/// - a write of either method of `Config`, by name or through `setattr` or `delattr`
/// - a call of `addinivalue_line` that adds a pattern, or of a function that does, which the
///   function may not make each time it runs (see [`calls_on_every_way`]), and every such call of
///   a generator function or a coroutine function, whose call runs none of its body
/// - `inicfg` of the configuration handed to other code or written, which pytest 8 reads an
///   option from until it has cached it
///
/// the options of the command line are not read for them once pytest is configured, so
/// `config.option.override_ini` changes none, and the rest of the configuration's private state,
/// such as `_inicache`, is pytest's own, outside what is read
///
/// a function of the project or of an installed package it calls is read in turn, whose writes
/// are its writes. one whose writes that are not read are in a module that is not checked has
/// them reported at the call. a function of pytest's own adds nothing to the naming options, but
/// through `addinivalue_line` and the list `getini` returns, which are read where they are called
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _, _, _| OptionWrites::default(),
    heap_size = ruff_memory_usage::heap_size,
)]
fn function_option_writes<'db>(
    db: &'db dyn Db,
    function: Definition<'db>,
    spec: Option<Definition<'db>>,
    configuration: ConfigurationParameters,
) -> OptionWrites<'db> {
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
        /// the module of the function
        file: ProgramFile<'db>,
        /// the scope of the function's body
        scope: ScopeId<'db>,
        /// pytest's `Config`
        config: Option<ClassLiteral<'db>>,
        /// `argparse`'s `Namespace`
        namespace: Option<ClassLiteral<'db>>,
        found: OptionWrites<'db>,
        /// the calls the function makes each time it runs (see [`calls_on_every_way`])
        made: FxHashSet<TextRange>,
        /// the names of the parameters that hold the configuration (see
        /// [`ConfigurationParameters`])
        configuration_parameters: Vec<Name>,
        /// the bodies of the `for` statements of the function that run them once for each value
        /// they are given, each a literal string, by the range of the name the loop binds (see
        /// [`literal_loops`])
        literal_loops: FxHashMap<TextRange, TextRange>,
        /// the expressions whose value is only tested, compared with literals or iterated over,
        /// which no code is handed. an expression is recorded as its parent is visited, before
        /// the expression itself is
        confined: FxHashSet<TextRange>,
    }

    impl<'db> Writes<'db> {
        /// records what the clauses `generators` iterate over and test as only iterated over and
        /// tested
        fn confine_generators(&mut self, generators: &[ast::Comprehension]) {
            for generator in generators {
                self.confine(&generator.iter);
                for condition in &generator.ifs {
                    self.confine(condition);
                }
            }
        }

        /// records `expression` as one whose value is only tested, and the operands of a boolean
        /// operation it is, which are only tested too
        fn confine(&mut self, expression: &ast::Expr) {
            self.confined.insert(expression.range());
            if let ast::Expr::BoolOp(operation) = expression {
                for value in &operation.values {
                    self.confine(value);
                }
            }
        }

        /// records a write to the naming options at `range` that is not read
        fn unread(&mut self, range: TextRange, unread: UnreadNaming) {
            self.found.naming.record_unread(UnreadNamingWrite {
                file: self.file,
                range,
                unread,
            });
        }

        fn holder(&self, expression: &ast::Expr) -> Holder {
            self.holder_of(self.typing.type_of(expression))
        }

        fn holder_of(&self, ty: Type<'db>) -> Holder {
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

        /// whether `expression` may hold `Config` or a subclass of it, through which a method is
        /// called unbound, as `Config.addinivalue_line(config, ...)` and
        /// `type(config).addinivalue_line(config, ...)` call it: a class whose instances may be
        /// the configuration (see [`super::markers::may_be_config`])
        fn holds_config_class(&self, expression: &ast::Expr) -> bool {
            let instance = match self.typing.type_of(expression) {
                Type::ClassLiteral(class) => class.to_non_generic_instance(self.db, &self.env),
                Type::SubclassOf(subclass) => subclass.to_instance(self.db, &self.env),
                _ => return false,
            };
            super::markers::may_be_config(self.db, &self.env, instance, self.config)
        }

        /// whether the configuration's `Config` has the attribute `name`
        fn config_has(&self, name: &str) -> bool {
            self.config.is_some_and(|config| {
                matches!(
                    config
                        .to_non_generic_instance(self.db, &self.env)
                        .member(self.db, &self.env, name)
                        .place,
                    crate::place::Place::Defined(_)
                )
            })
        }

        /// reads a write at `range` of the attribute `name` of what `holder` holds, `None` for a
        /// name that is not written as a literal
        fn write_attribute(&mut self, holder: Holder, name: Option<&str>, range: TextRange) {
            match (holder, name) {
                (Holder::Neither, _) => {}
                (Holder::Namespace, None) => self.found.selection = true,
                (Holder::Config, None) => self.found.selection = true,
                (Holder::Namespace, Some(name)) => {
                    self.found.selection |= SELECTION_OPTIONS.contains(&name);
                }
                (Holder::Config, Some(name)) => {
                    if self.config_has(name) {
                        self.found.selection = true;
                        if NAMING_METHODS.contains(&name) {
                            self.unread(range, UnreadNaming::ConfigAttribute);
                        }
                    }
                }
            }
        }

        fn write(&mut self, target: &ast::Expr) {
            match target {
                ast::Expr::Attribute(attribute) => {
                    let holder = self.holder(&attribute.value);
                    self.write_attribute(holder, Some(attribute.attr.as_str()), attribute.range());
                }
                ast::Expr::Subscript(subscript) => {
                    if self.holder(&subscript.value) != Holder::Neither {
                        self.found.selection = true;
                    }
                }
                ast::Expr::Tuple(ast::ExprTuple { elts, .. })
                | ast::Expr::List(ast::ExprList { elts, .. }) => {
                    for element in elts {
                        self.write(element);
                    }
                }
                ast::Expr::Starred(starred) => self.write(&starred.value),
                _ => {}
            }
        }

        /// whether `expression` may hold the configuration, as a value whose type the checker
        /// cannot see into may (see [`super::markers::may_be_config`])
        fn may_be_config(&self, expression: &ast::Expr) -> bool {
            super::markers::may_be_config(
                self.db,
                &self.env,
                self.typing.type_of(expression),
                self.config,
            )
        }

        /// whether `expression` holds the configuration: a value its type makes pytest's `Config`
        /// or a subclass of it, or a name whose only binding reaching it is one of the parameters
        /// that hold the configuration
        fn is_config(&self, expression: &ast::Expr) -> bool {
            if self.holder(expression) == Holder::Config {
                return true;
            }
            let ast::Expr::Name(name) = expression else {
                return false;
            };
            let [definition] =
                super::marks::statically_reaching_definitions(self.db, self.scope, name)[..]
            else {
                return false;
            };
            definition.scope(self.db) == self.scope
                && matches!(
                    definition.kind(self.db),
                    DefinitionKind::Parameter(ParameterDefinitionNodeKind::Parameter(..))
                )
                && self.configuration_parameters.contains(&name.id)
        }

        /// the parameters of `callee`, the function `call` calls, that `call` passes the
        /// configuration to (see [`ConfigurationParameters`]). a decorated function may be called
        /// with other arguments than the call's
        fn configuration_passed(
            &self,
            call: &ast::ExprCall,
            callee: Definition<'db>,
        ) -> ConfigurationParameters {
            let DefinitionKind::Function(node) = callee.kind(self.db) else {
                return ConfigurationParameters::default();
            };
            let parsed = parsed_module(self.db, callee.python_file(self.db)).load(self.db);
            let node = node.node(&parsed);
            if !node.decorator_list.is_empty() {
                return ConfigurationParameters::default();
            }
            let parameters = &node.parameters;
            let positional = parameters.posonlyargs.len() + parameters.args.len();
            let mut passed = ConfigurationParameters::default();
            for (index, argument) in call.arguments.args.iter().enumerate() {
                // what an unpacked argument fills is not known, nor what any argument after it
                // fills
                if argument.is_starred_expr() || index >= positional {
                    break;
                }
                if self.is_config(argument) {
                    passed.add(index);
                }
            }
            for keyword in &call.arguments.keywords {
                if let Some(name) = &keyword.arg
                    && let Some(index) = parameters
                        .iter_non_variadic_params()
                        .position(|parameter| parameter.name().id == name.id)
                    && index >= parameters.posonlyargs.len()
                    && self.is_config(&keyword.value)
                {
                    passed.add(index);
                }
            }
            passed
        }

        /// how the argument `argument` of `call` passes the string literals `literals` its type
        /// may be
        fn passes(&self, call: &ast::ExprCall, argument: &ast::Expr, literals: &[&str]) -> Passed {
            if literals.len() == 1 {
                return Passed::One;
            }
            let ast::Expr::Name(name) = argument else {
                return Passed::OneOf;
            };
            let [definition] =
                super::marks::statically_reaching_definitions(self.db, self.scope, name)[..]
            else {
                return Passed::OneOf;
            };
            if definition.scope(self.db) != self.scope {
                return Passed::OneOf;
            }
            let DefinitionKind::For(target) = definition.kind(self.db) else {
                return Passed::OneOf;
            };
            let parsed = parsed_module(self.db, self.file.python_file(self.db)).load(self.db);
            // the loop's `else` runs once, with the last value
            match self.literal_loops.get(&target.target(&parsed).range()) {
                Some(body) if body.contains_range(call.range()) => Passed::Each(*body),
                _ => Passed::OneOf,
            }
        }

        /// whether the attribute name `name`, an argument of `getattr`, `setattr` or `delattr`,
        /// may be one of [`NAMING_METHODS`]: one of the literals its type may be, or a string that
        /// is not a literal. a call missing it raises
        fn may_name_naming_method(&self, name: Option<&ast::Expr>) -> bool {
            name.is_some_and(|name| {
                self.literals(name)
                    .is_none_or(|names| names.iter().any(|name| NAMING_METHODS.contains(name)))
            })
        }

        /// whether the attribute name `name` is a literal that may be one of [`NAMING_METHODS`]
        fn names_naming_method(&self, name: Option<&ast::Expr>) -> bool {
            name.and_then(|name| self.literals(name))
                .is_some_and(|names| names.iter().any(|name| NAMING_METHODS.contains(name)))
        }

        /// the string literals the argument `expression` may be, `None` where it may be another
        /// string
        fn literals(&self, expression: &ast::Expr) -> Option<Vec<&'db str>> {
            string_literals(self.db, self.typing.type_of(expression))
        }

        /// reads `receiver.addinivalue_line(name, line)`, which adds `line` to the option `name`
        /// where `receiver` is the configuration, its arguments starting at the positional
        /// argument `offset`, past the configuration a call of the unbound method is given, which
        /// is then `receiver`
        fn add_line(&mut self, call: &ast::ExprCall, receiver: Option<&ast::Expr>, offset: usize) {
            let arguments = &call.arguments;
            if arguments.args.iter().any(ast::Expr::is_starred_expr)
                || arguments
                    .keywords
                    .iter()
                    .any(|keyword| keyword.arg.is_none())
            {
                self.unread(call.range(), UnreadNaming::Line(None));
                return;
            }
            // a call missing either argument raises, and adds nothing
            let (Some(name), Some(line)) = (
                arguments.find_argument_value("name", offset),
                arguments.find_argument_value("line", offset + 1),
            ) else {
                return;
            };
            let Some(names) = self.literals(name) else {
                self.unread(call.range(), UnreadNaming::Line(None));
                return;
            };
            let options: Vec<NamingOption> = names
                .iter()
                .copied()
                .filter_map(NamingOption::named)
                .collect();
            let Some(lines) = self.literals(line) else {
                if let [option] = options.as_slice() {
                    self.unread(call.range(), UnreadNaming::Line(Some(*option)));
                } else if !options.is_empty() {
                    self.unread(call.range(), UnreadNaming::Line(None));
                }
                return;
            };
            if options.is_empty() || lines.is_empty() {
                return;
            }
            if !self.made.contains(&call.range()) {
                self.unread(call.range(), UnreadNaming::Conditional);
                return;
            }
            if !receiver.is_some_and(|receiver| self.is_config(receiver)) {
                self.unread(call.range(), UnreadNaming::Receiver);
                return;
            }
            // a run passes one of the literals an argument may be, but where a loop passes each,
            // and two loops each combination of theirs
            let each = match (
                self.passes(call, name, &names),
                self.passes(call, line, &lines),
            ) {
                (Passed::OneOf, _) | (_, Passed::OneOf) => false,
                (Passed::Each(first), Passed::Each(second)) => first != second,
                _ => true,
            };
            if !each {
                self.unread(call.range(), UnreadNaming::OneOf);
                return;
            }
            for option in &options {
                for line in &lines {
                    self.found.naming.patterns.option_mut(*option).add(line);
                }
            }
            self.found.naming.record_written(NamingSite {
                file: self.file,
                range: call.range(),
            });
        }

        /// reads `config.getini(name)`, whose list may be added to where `name` may be one of the
        /// naming options or a string that is not a literal, its arguments starting at the
        /// positional argument `offset` (see [`Self::add_line`])
        fn get_option(&mut self, call: &ast::ExprCall, offset: usize) {
            // a list no code is handed is not added to
            if self.confined.contains(&call.range()) {
                return;
            }
            let arguments = &call.arguments;
            let names = arguments
                .find_argument_value("name", offset)
                .filter(|_| {
                    !arguments.args.iter().any(ast::Expr::is_starred_expr)
                        && arguments
                            .keywords
                            .iter()
                            .all(|keyword| keyword.arg.is_some())
                })
                .and_then(|name| self.literals(name));
            let Some(names) = names else {
                self.unread(call.range(), UnreadNaming::List(None));
                return;
            };
            let options: Vec<NamingOption> =
                names.into_iter().filter_map(NamingOption::named).collect();
            if let [option] = options.as_slice() {
                self.unread(call.range(), UnreadNaming::List(Some(*option)));
            } else if !options.is_empty() {
                self.unread(call.range(), UnreadNaming::List(None));
            }
        }

        /// reads what calling `callee` at `call` writes, one of `callees`, what the call resolves
        /// to (see [`calls_alone`])
        fn call_function(
            &mut self,
            call: &ast::ExprCall,
            callee: Definition<'db>,
            callees: &[Resolved<'db>],
        ) {
            let file = callee.program_file(self.db);
            let configuration = self.configuration_passed(call, callee);
            let writes = function_option_writes(self.db, callee, None, configuration);
            self.found.selection |= writes.selection;
            if super::markers::is_pytests_own(self.db, file) {
                return;
            }
            let naming = &writes.naming;
            // a write in a module that is not checked is reported where the call is
            let is_checked = |file: ProgramFile<'db>| self.db.should_check_file(file.file(self.db));
            if !self.made.contains(&call.range()) {
                if naming.written_sites().next().is_some() {
                    self.unread(call.range(), UnreadNaming::Conditional);
                }
            } else if naming.written_sites().next().is_some()
                && !calls_alone(self.db, self.scope, &call.func, callees)
            {
                self.unread(call.range(), UnreadNaming::Callee);
            } else {
                self.found.naming.patterns.merge(&naming.patterns);
                for site in naming.written_sites() {
                    self.found.naming.record_written(if is_checked(site.file) {
                        site
                    } else {
                        NamingSite {
                            file: self.file,
                            range: call.range(),
                        }
                    });
                }
            }
            for write in &naming.unread {
                if is_checked(write.file) {
                    self.found.naming.record_unread(write.clone());
                } else {
                    self.unread(call.range(), UnreadNaming::Call);
                }
            }
        }
    }

    impl<'ast> ruff_python_ast::visitor::Visitor<'ast> for Writes<'_> {
        fn visit_stmt(&mut self, statement: &'ast ast::Stmt) {
            let written: Vec<&ast::Expr> = match statement {
                ast::Stmt::FunctionDef(_) | ast::Stmt::ClassDef(_) => return,
                ast::Stmt::Assign(assign) => assign.targets.iter().collect(),
                ast::Stmt::AnnAssign(assign) => vec![&*assign.target],
                ast::Stmt::AugAssign(assign) => vec![&*assign.target],
                ast::Stmt::Delete(delete) => delete.targets.iter().collect(),
                _ => Vec::new(),
            };
            for target in written {
                self.write(target);
            }
            match statement {
                ast::Stmt::For(statement) => self.confine(&statement.iter),
                ast::Stmt::While(statement) => self.confine(&statement.test),
                ast::Stmt::Assert(statement) => self.confine(&statement.test),
                ast::Stmt::If(statement) => {
                    self.confine(&statement.test);
                    for clause in &statement.elif_else_clauses {
                        if let Some(test) = &clause.test {
                            self.confine(test);
                        }
                    }
                }
                _ => {}
            }
            ruff_python_ast::visitor::walk_stmt(self, statement);
        }

        fn visit_expr(&mut self, expression: &'ast ast::Expr) {
            match expression {
                // either method read other than to call it, as `add = config.addinivalue_line`
                // does, may be called with anything
                ast::Expr::Attribute(attribute)
                    if attribute.ctx.is_load()
                        && NAMING_METHODS.contains(&attribute.attr.as_str())
                        && (self.may_be_config(&attribute.value)
                            || self.holds_config_class(&attribute.value)) =>
                {
                    self.unread(attribute.range(), UnreadNaming::Method);
                }
                // the mapping pytest reads an option from where it has not read it yet, which
                // pytest 8 does for each option it is first asked for. reading an item of it or
                // only testing or iterating over it changes nothing
                ast::Expr::Attribute(attribute)
                    if attribute.ctx.is_load()
                        && attribute.attr.as_str() == CONFIG_FILE_OPTIONS
                        && self.holder(&attribute.value) == Holder::Config
                        && !self.confined.contains(&attribute.range()) =>
                {
                    self.unread(attribute.range(), UnreadNaming::ConfigAttribute);
                }
                // reading an item hands the value to no code but its type's, which for the list
                // pytest keeps an option in is the builtin `list`'s
                ast::Expr::Subscript(subscript) if subscript.ctx.is_load() => {
                    self.confine(&subscript.value);
                }
                // a value formatted into an f-string is handed to its type's `__format__` alone
                ast::Expr::FString(fstring) => {
                    for element in fstring.value.elements() {
                        if let ast::InterpolatedStringElement::Interpolation(interpolation) =
                            element
                        {
                            self.confine(&interpolation.expression);
                        }
                    }
                }
                // a comparison with literals, or displays of them, hands the other operand to no
                // code but theirs
                ast::Expr::Compare(compare) => {
                    let operands = &compare.operands;
                    for (index, operand) in operands.iter().enumerate() {
                        if operands
                            .iter()
                            .enumerate()
                            .all(|(other, value)| other == index || is_inert_operand(value))
                        {
                            self.confine(operand);
                        }
                    }
                }
                ast::Expr::UnaryOp(operation) if operation.op == ast::UnaryOp::Not => {
                    self.confine(&operation.operand);
                }
                ast::Expr::If(conditional) => self.confine(&conditional.test),
                ast::Expr::ListComp(ast::ExprListComp { generators, .. })
                | ast::Expr::SetComp(ast::ExprSetComp { generators, .. })
                | ast::Expr::Generator(ast::ExprGenerator { generators, .. }) => {
                    self.confine_generators(generators);
                }
                ast::Expr::DictComp(comprehension) => {
                    self.confine_generators(&comprehension.generators);
                }
                _ => {}
            }
            if let ast::Expr::Call(call) = expression {
                // pytest's own methods of the configuration that add to its naming options, read
                // where they are called rather than through their bodies
                if let ast::Expr::Attribute(attribute) = call.func.as_ref()
                    && NAMING_METHODS.contains(&attribute.attr.as_str())
                    && let Some(offset) = if self.may_be_config(&attribute.value) {
                        Some(0)
                    } else if self.holds_config_class(&attribute.value) {
                        Some(1)
                    } else {
                        None
                    }
                {
                    if attribute.attr.as_str() == "addinivalue_line" {
                        let receiver = if offset == 0 {
                            Some(&*attribute.value)
                        } else {
                            call.arguments
                                .args
                                .first()
                                .filter(|receiver| !receiver.is_starred_expr())
                        };
                        self.add_line(call, receiver, offset);
                    } else {
                        self.get_option(call, offset);
                    }
                    self.visit_expr(&attribute.value);
                    ruff_python_ast::visitor::walk_arguments(self, &call.arguments);
                    return;
                }
                let first = call.arguments.args.first();
                // what is called is read through what the names it is spelled with resolve to,
                // which types nothing, a name bound nowhere being a builtin
                let mut visited = FxHashSet::default();
                let callees = resolved_values(self.db, self.scope, &call.func, &mut visited);
                if callees.is_empty()
                    && let ast::Expr::Name(name) = call.func.as_ref()
                    && super::marks::statically_reaching_definitions(self.db, self.scope, name)
                        .is_empty()
                    && let Some(first) = first
                {
                    let holder = self.holder(first);
                    match name.id.as_str() {
                        "setattr" | "delattr" => {
                            let attribute = call.arguments.args.get(1);
                            let written = match attribute {
                                Some(ast::Expr::StringLiteral(literal)) => {
                                    Some(literal.value.to_str())
                                }
                                _ => None,
                            };
                            self.write_attribute(holder, written, call.range());
                            // the attribute's name is read by its type, a literal or any string
                            if holder == Holder::Config && self.may_name_naming_method(attribute) {
                                self.unread(call.range(), UnreadNaming::ConfigAttribute);
                            }
                        }
                        "vars" => {
                            if holder != Holder::Neither {
                                self.found.selection = true;
                            }
                        }
                        // either method read by its name, as reading the attribute is, of what
                        // may be the configuration. a name that may be any attribute is read of
                        // what is the configuration by its type, as `config` of a hook is
                        "getattr"
                            if (holder == Holder::Config
                                && self.may_name_naming_method(call.arguments.args.get(1)))
                                || (self.may_be_config(first)
                                    && self.names_naming_method(call.arguments.args.get(1))) =>
                        {
                            self.unread(call.range(), UnreadNaming::Method);
                        }
                        name if READING_BUILTINS.contains(&name) => {
                            for argument in &call.arguments.args {
                                self.confine(argument);
                            }
                        }
                        _ => {}
                    }
                } else {
                    for callee in &callees {
                        let Resolved::Definition(callee) = callee else {
                            continue;
                        };
                        if !matches!(callee.kind(self.db), DefinitionKind::Function(_))
                            || super::is_standard_library(self.db, callee.program_file(self.db))
                        {
                            continue;
                        }
                        self.call_function(call, *callee, &callees);
                    }
                }
                // a string's `join` reads the strings it is given, and keeps none of what holds
                // them
                if let ast::Expr::Attribute(attribute) = call.func.as_ref()
                    && attribute.attr.as_str() == "join"
                    && attribute.value.is_string_literal_expr()
                    && let [argument] = &call.arguments.args[..]
                    && call.arguments.keywords.is_empty()
                {
                    self.confine(argument);
                }
            }
            ruff_python_ast::visitor::walk_expr(self, expression);
        }
    }

    let _home = super::project::HomeComputation::enter("pytest::nodes::function_option_writes");
    let unreadable = OptionWrites {
        selection: true,
        naming: NamingWidening::default(),
    };
    let DefinitionKind::Function(node) = function.kind(db) else {
        return unreadable;
    };
    if function.file(db).is_stub(db) {
        return unreadable;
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
    let index = semantic_index(db, file);
    // pluggy calls a generator function or a coroutine function that is a hook without running its
    // body, and refuses a wrapper, which it would run, for a historic hook, as each of
    // `PRE_COLLECTION_HOOKS` is
    let made = if node.is_async
        || index
            .node_scope(NodeWithScopeRef::Function(node))
            .is_generator_function(index)
    {
        FxHashSet::default()
    } else {
        calls_on_every_way(&node.body)
    };
    let typing = HookTyping::new(db, function, node, spec);
    let literal_loops = literal_loops(&typing, &node.body);
    let mut writes = Writes {
        db,
        env: ProgramEnvironment::from_file(file),
        typing,
        file,
        scope: semantic_index(db, file)
            .node_scope(NodeWithScopeRef::Function(node))
            .to_scope_id(db, file),
        config,
        namespace,
        found: OptionWrites::default(),
        made,
        configuration_parameters: node
            .parameters
            .iter_non_variadic_params()
            .enumerate()
            .filter(|(index, _)| configuration.contains(*index))
            .map(|(_, parameter)| parameter.name().id.clone())
            .collect(),
        literal_loops,
        confined: FxHashSet::default(),
    };
    ruff_python_ast::visitor::Visitor::visit_body(&mut writes, &node.body);
    writes.found
}

/// the parameters of a function that hold pytest's configuration, by their index among the
/// parameters that are not variadic, as every call reading the function passes it to them: a
/// helper a hook calls as `helper(config)`. a parameter past the 64th is never one
#[derive(Debug, Clone, Copy, Default, Eq, PartialEq, Hash, get_size2::GetSize)]
pub(super) struct ConfigurationParameters(u64);

impl ConfigurationParameters {
    fn add(&mut self, index: usize) {
        if let Some(bit) = u32::try_from(index)
            .ok()
            .and_then(|index| 1u64.checked_shl(index))
        {
            self.0 |= bit;
        }
    }

    fn contains(self, index: usize) -> bool {
        u32::try_from(index)
            .ok()
            .and_then(|index| 1u64.checked_shl(index))
            .is_some_and(|bit| self.0 & bit != 0)
    }
}

/// how a call passes an argument whose type is a union of literals (see
/// [`function_option_writes`])
#[derive(Clone, Copy)]
enum Passed {
    /// the one literal it is
    One,
    /// each of them, one in each run of the body of the `for` at the range
    Each(TextRange),
    /// one of them, which may be any
    OneOf,
}

/// the builtins that read the list they are handed and keep nothing through which it can be added
/// to
const READING_BUILTINS: [&str; 17] = [
    "len",
    "list",
    "tuple",
    "set",
    "frozenset",
    "sorted",
    "print",
    "str",
    "repr",
    "bool",
    "any",
    "all",
    "min",
    "max",
    "isinstance",
    "id",
    "type",
];

/// the bodies of the `for` statements of `body` that run them once for each value of a display of
/// string literals, by the range of the name each binds (see [`runs_for_each_value`]), typed by
/// `typing`. a nested function or class is not read
fn literal_loops(typing: &HookTyping<'_>, body: &[ast::Stmt]) -> FxHashMap<TextRange, TextRange> {
    use ruff_python_ast::statement_visitor::{StatementVisitor, walk_stmt};

    struct Loops<'a, 'db> {
        typing: &'a HookTyping<'db>,
        found: FxHashMap<TextRange, TextRange>,
    }

    impl<'ast> StatementVisitor<'ast> for Loops<'_, '_> {
        fn visit_stmt(&mut self, statement: &'ast ast::Stmt) {
            match statement {
                ast::Stmt::FunctionDef(_) | ast::Stmt::ClassDef(_) => return,
                ast::Stmt::For(ast::StmtFor {
                    target, iter, body, ..
                }) if target.is_name_expr() && runs_for_each_value(statement) => {
                    let (ast::Expr::Tuple(ast::ExprTuple { elts, .. })
                    | ast::Expr::List(ast::ExprList { elts, .. })
                    | ast::Expr::Set(ast::ExprSet { elts, .. })) = iter.as_ref()
                    else {
                        return;
                    };
                    if let (Some(first), Some(last)) = (body.first(), body.last())
                        && elts.iter().all(|element| {
                            self.typing.type_of(element).as_string_literal().is_some()
                        })
                    {
                        self.found
                            .insert(target.range(), TextRange::new(first.start(), last.end()));
                    }
                }
                _ => {}
            }
            walk_stmt(self, statement);
        }
    }

    let mut loops = Loops {
        typing,
        found: FxHashMap::default(),
    };
    loops.visit_body(body);
    loops.found
}

/// whether the call of `callee`, written in `scope`, which resolves to `callees`, calls the one
/// function it resolves to on every run: its name is bound to that function alone, and both what
/// the name is bound by and the function's own binding are made once and for all (see
/// [`binds_surely`]). an attribute is read through what its module binds
fn calls_alone<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
    callee: &ast::Expr,
    callees: &[Resolved<'db>],
) -> bool {
    let [Resolved::Definition(function)] = callees else {
        return false;
    };
    if !binds_surely(db, *function) {
        return false;
    }
    match callee {
        ast::Expr::Name(name) => matches!(
            super::marks::statically_reaching_definitions(db, scope, name)[..],
            [binding] if binds_surely(db, binding)
        ),
        _ => true,
    }
}

/// the methods of pytest's `Config` through which a hook adds to its naming options
const NAMING_METHODS: [&str; 2] = ["addinivalue_line", "getini"];

/// the attribute of pytest's `Config` holding the options its configuration file sets
const CONFIG_FILE_OPTIONS: &str = "inicfg";

/// whether `expression` is a literal, or a display of literals, whose comparison with another
/// value runs no code but its own type's
fn is_inert_operand(expression: &ast::Expr) -> bool {
    match expression {
        ast::Expr::List(ast::ExprList { elts, .. })
        | ast::Expr::Tuple(ast::ExprTuple { elts, .. })
        | ast::Expr::Set(ast::ExprSet { elts, .. }) => elts.iter().all(is_inert_operand),
        expression => expression.is_literal_expr(),
    }
}

/// the calls a function whose body is `body` makes each time it runs: those no `return` before
/// them may skip, outside what may not run each time the statement or expression holding it does:
///
/// - a branch of an `if`, the body and `else` of a loop, the case of a `match` and a conditional
///   expression's branch. a `for` over a display of one or more values, none of them starred,
///   whose body has no `break`, `continue` or `return`, runs its body and its `else` for each
///   value, so that a call there is made with each value the loop's target may be
/// - the body, handlers and `else` of a `try`, and the body of a `with`, whose context manager may
///   suppress what a statement before the call raises, and an `assert`, which `-O` leaves out
/// - an operand of a boolean operation past the first, a comparison's past its second, what a
///   comprehension computes past its first iterable, and a `lambda`
///
/// a `raise` the function does not catch leaves the hook it is called from, which pytest does not
/// catch, so that a run that collects any test made every call before it. a nested function or
/// class is not read, as [`function_option_writes`] does not read it
fn calls_on_every_way(body: &[ast::Stmt]) -> FxHashSet<TextRange> {
    use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};

    #[derive(Default)]
    struct Calls {
        /// how many of the parts that may not run enclose what is visited
        conditional: usize,
        /// whether a `return` has been visited, which may skip what follows it
        returned: bool,
        made: FxHashSet<TextRange>,
    }

    impl Calls {
        /// visits what `visit` visits as what may not run. what is visited again here is first
        /// visited as what always runs, and stays made
        fn conditionally(&mut self, visit: impl FnOnce(&mut Self)) {
            self.conditional += 1;
            visit(self);
            self.conditional -= 1;
        }
    }

    impl<'ast> Visitor<'ast> for Calls {
        fn visit_stmt(&mut self, statement: &'ast ast::Stmt) {
            match statement {
                ast::Stmt::FunctionDef(_) | ast::Stmt::ClassDef(_) => {}
                ast::Stmt::Return(_) => {
                    walk_stmt(self, statement);
                    self.returned = true;
                }
                ast::Stmt::If(ast::StmtIf { test, .. })
                | ast::Stmt::While(ast::StmtWhile { test, .. }) => {
                    self.visit_expr(test);
                    self.conditionally(|calls| walk_stmt(calls, statement));
                }
                ast::Stmt::For(ast::StmtFor { iter, .. }) if !runs_for_each_value(statement) => {
                    self.visit_expr(iter);
                    self.conditionally(|calls| walk_stmt(calls, statement));
                }
                ast::Stmt::With(with) => {
                    for item in &with.items {
                        self.visit_expr(&item.context_expr);
                    }
                    self.conditionally(|calls| walk_stmt(calls, statement));
                }
                ast::Stmt::Match(ast::StmtMatch { subject, .. }) => {
                    self.visit_expr(subject);
                    self.conditionally(|calls| walk_stmt(calls, statement));
                }
                ast::Stmt::Try(ast::StmtTry { finalbody, .. }) => {
                    self.conditionally(|calls| walk_stmt(calls, statement));
                    self.visit_body(finalbody);
                }
                ast::Stmt::Assert(_) => self.conditionally(|calls| walk_stmt(calls, statement)),
                _ => walk_stmt(self, statement),
            }
        }

        fn visit_expr(&mut self, expression: &'ast ast::Expr) {
            if expression.is_call_expr() && self.conditional == 0 && !self.returned {
                self.made.insert(expression.range());
            }
            match expression {
                ast::Expr::BoolOp(ast::ExprBoolOp { values, .. }) => {
                    if let Some(first) = values.first() {
                        self.visit_expr(first);
                    }
                }
                ast::Expr::Compare(ast::ExprCompare { operands, .. }) => {
                    for operand in operands.iter().take(2) {
                        self.visit_expr(operand);
                    }
                }
                ast::Expr::If(ast::ExprIf { test, .. }) => self.visit_expr(test),
                ast::Expr::ListComp(ast::ExprListComp { generators, .. })
                | ast::Expr::SetComp(ast::ExprSetComp { generators, .. })
                | ast::Expr::Generator(ast::ExprGenerator { generators, .. }) => {
                    if let Some(first) = generators.first() {
                        self.visit_expr(&first.iter);
                    }
                }
                ast::Expr::DictComp(comprehension) => {
                    if let Some(first) = comprehension.generators.first() {
                        self.visit_expr(&first.iter);
                    }
                }
                ast::Expr::Lambda(_) => {}
                _ => {
                    walk_expr(self, expression);
                    return;
                }
            }
            self.conditionally(|calls| walk_expr(calls, expression));
        }
    }

    let mut calls = Calls::default();
    calls.visit_body(body);
    calls.made
}

/// whether `statement` is a `for` that runs its body and its `else` once for each value it is
/// given, on every way through it: a loop over a display of one or more values, none of them
/// starred, whose body has no `break` or `continue` of the loop and no `return`
fn runs_for_each_value(statement: &ast::Stmt) -> bool {
    use ruff_python_ast::visitor::{Visitor, walk_stmt};

    /// whether a statement visited may leave the loop before it has run for each value
    #[derive(Default)]
    struct Leaves {
        /// how many loops inside the loop enclose what is visited, of which a `break` or a
        /// `continue` leaves only the innermost
        nested: usize,
        leaves: bool,
    }

    impl<'ast> Visitor<'ast> for Leaves {
        fn visit_stmt(&mut self, statement: &'ast ast::Stmt) {
            match statement {
                ast::Stmt::FunctionDef(_) | ast::Stmt::ClassDef(_) => {}
                ast::Stmt::Return(_) => self.leaves = true,
                ast::Stmt::Break(_) | ast::Stmt::Continue(_) => self.leaves |= self.nested == 0,
                // a `break` in a loop's `else` leaves the loop around it
                ast::Stmt::For(ast::StmtFor { body, orelse, .. })
                | ast::Stmt::While(ast::StmtWhile { body, orelse, .. }) => {
                    self.nested += 1;
                    self.visit_body(body);
                    self.nested -= 1;
                    self.visit_body(orelse);
                }
                _ => walk_stmt(self, statement),
            }
        }
    }

    let ast::Stmt::For(ast::StmtFor {
        is_async: false,
        iter,
        body,
        ..
    }) = statement
    else {
        return false;
    };
    let (ast::Expr::Tuple(ast::ExprTuple { elts, .. })
    | ast::Expr::List(ast::ExprList { elts, .. })
    | ast::Expr::Set(ast::ExprSet { elts, .. })) = iter.as_ref()
    else {
        return false;
    };
    if elts.is_empty() || elts.iter().any(ast::Expr::is_starred_expr) {
        return false;
    }
    let mut leaves = Leaves::default();
    leaves.visit_body(body);
    !leaves.leaves
}

/// the hooks pytest is sure to call for a plugin as it registers it, and so before it collects
/// any test the plugin sees: the hooks `_pytest/hookspec.py` declares `historic=True` in pytest
/// 8.0 to 9.2 whose historic call pytest makes before any plugin but its own is registered. pluggy
/// calls a historic hook of a plugin registered after that call as it registers the plugin
/// (`HookCaller._maybe_apply_history`), and pytest makes these calls before it collects
/// (`Config.__init__` for `pytest_addoption`, `Config.parse` for `pytest_addhooks`,
/// `PytestPluginManager.register` for `pytest_plugin_registered`, and `Config._do_configure`,
/// which `wrap_session` calls before `pytest_collection`, for `pytest_configure`)
///
/// `pytest_warning_recorded` is historic too, but pytest calls it only once a warning is recorded,
/// so a plugin may be registered before it is ever called. another hook, `pytest_sessionstart`
/// among them, pytest calls for the plugins registered by then, which for a `conftest.py` depends
/// on the arguments a run is given
const PRE_COLLECTION_HOOKS: [&str; 4] = [
    "pytest_addhooks",
    "pytest_plugin_registered",
    "pytest_addoption",
    "pytest_configure",
];

/// whether pytest is sure to call the hook `hook` of a plugin before it collects the tests the
/// plugin sees (see [`PRE_COLLECTION_HOOKS`])
fn is_pre_collection_hook(hook: &Name) -> bool {
    PRE_COLLECTION_HOOKS.contains(&hook.as_str())
}

/// whether a decorator of the function `definition` is called with a `specname`, which may register
/// it under a hook other than the one it is named for, as `@pytest.hookimpl(specname="...")` does
fn may_be_specnamed<'db>(db: &'db dyn Db, definition: Definition<'db>) -> bool {
    let DefinitionKind::Function(node) = definition.kind(db) else {
        return false;
    };
    let parsed = parsed_module(db, definition.python_file(db)).load(db);
    node.node(&parsed).decorator_list.iter().any(|decorator| {
        matches!(&decorator.expression, ast::Expr::Call(call)
            if call.arguments.find_keyword("specname").is_some())
    })
}

/// whether a value of `ty` may be a routine, which pytest's plugin manager reads a hook from
/// (`inspect.isroutine` of what the plugin's attribute holds): a function, a method, a builtin, a
/// method wrapper, or an instance of a class with `__get__`. a class, a module and an instance of a
/// class with neither of those types nor a `__get__` are not, as `pytest_args = ("-x",)` is not
fn may_be_routine<'db>(db: &'db dyn Db, env: &ProgramEnvironment<'db>, ty: Type<'db>) -> bool {
    if ty.is_dynamic() {
        return true;
    }
    match ty {
        Type::Never => false,
        Type::Union(union) => union
            .elements(db)
            .iter()
            .any(|element| may_be_routine(db, env, *element)),
        // `inspect.isclass` comes first
        Type::ClassLiteral(_) | Type::GenericAlias(_) | Type::SubclassOf(_) => false,
        Type::ModuleLiteral(_) => false,
        _ => {
            [
                KnownClass::FunctionType,
                KnownClass::BuiltinFunctionType,
                KnownClass::MethodType,
                KnownClass::MethodWrapperType,
            ]
            .into_iter()
            .any(|routine| !ty.is_disjoint_from(db, env, routine.to_instance(db, env)))
                || !ty.class_member(db, env, "__get__").place.is_undefined()
        }
    }
}

/// adds to `widening` what the definitions of the hook `hook`, its name where it is known, may add
/// to the naming options (see [`NamingWidening`]), each read as the hook `spec` specifies: a
/// function whose decorators keep it is read, and a value that may be a routine but is not read
/// is a write that is not read, reported at the binding, or where the hook is bound where it is
/// in a module that is not checked
///
/// a hook that is not one of [`PRE_COLLECTION_HOOKS`] adds nothing, as pytest may not have called
/// it by the time it collects the tests a pattern would name, and each write it makes is not read.
/// nor do `definitions` add anything unless they are `surely` what pytest reads, a single binding
/// made once and for all (see [`binds_surely`]): what one of them adds is a write that is not
/// read, reported at the binding
fn hooks_naming<'db>(
    db: &'db dyn Db,
    definitions: impl IntoIterator<Item = Definition<'db>>,
    spec: Option<Definition<'db>>,
    hook: Option<&Name>,
    surely: bool,
    widening: &mut NamingWidening<'db>,
) {
    let before_collection = hook.is_some_and(is_pre_collection_hook);
    let mut visited = FxHashSet::default();
    for binding in definitions {
        // an import that does not resolve binds no hook: pytest fails to import its module
        for value in definition_values(db, binding, &mut visited) {
            let Resolved::Definition(definition) = value else {
                // pluggy reads only a routine as a hook, which a module, as `import
                // pytest_asyncio` binds, is not
                continue;
            };
            if matches!(definition.kind(db), DefinitionKind::Function(_))
                && !definition.file(db).is_stub(db)
                && hook_decorators_keep_function(db, definition)
            {
                let writes = &function_option_writes(
                    db,
                    definition,
                    spec,
                    ConfigurationParameters::default(),
                )
                .naming;
                if !before_collection {
                    widening.merge_after_collection(writes, hook);
                } else if surely {
                    widening.merge(writes);
                } else {
                    let module = parsed_module(db, binding.python_file(db)).load(db);
                    widening.merge_unread(
                        writes,
                        UnreadNamingWrite {
                            file: binding.program_file(db),
                            range: binding.focus_range(db, &module).range(),
                            unread: UnreadNaming::Binding(hook.cloned()),
                        },
                    );
                }
                continue;
            }
            // what a hook pytest may call after it collects writes adds nothing, whatever it is
            if !before_collection {
                continue;
            }
            let file = definition.program_file(db);
            // an assignment binds the value it is given, which the type a `def` of the name
            // declares it to hold, its binding's type where the value is not one, is not
            let bound = match definition.kind(db) {
                DefinitionKind::Assignment(assignment) if assignment.unpack().is_none() => {
                    let parsed = parsed_module(db, definition.python_file(db)).load(db);
                    crate::types::definition_expression_type(
                        db,
                        definition,
                        assignment.value(&parsed),
                    )
                }
                _ => binding_type(db, definition),
            };
            if !may_be_routine(db, &ProgramEnvironment::from_file(file), bound) {
                continue;
            }
            let at = if db.should_check_file(file.file(db)) {
                definition
            } else {
                binding
            };
            let module = parsed_module(db, at.python_file(db)).load(db);
            widening.record_unread(UnreadNamingWrite {
                file: at.program_file(db),
                range: at.focus_range(db, &module).range(),
                unread: UnreadNaming::Hook,
            });
        }
    }
}

/// what the hooks the plugin module `file` binds may add to the naming options: every hook it
/// binds, each under the name pytest registers it by (see [`hooks_naming`]). pytest reads what the
/// module holds once it is imported, which is a binding of the name the module makes once and for
/// all (see [`binds_surely`]); a name it binds otherwise is read through every binding of it, none
/// of which adds a pattern
#[salsa::tracked(returns(ref), heap_size = ruff_memory_usage::heap_size)]
fn module_hooks_naming<'db>(db: &'db dyn Db, file: ProgramFile<'db>) -> NamingWidening<'db> {
    let _home = super::project::HomeComputation::enter("pytest::nodes::module_hooks_naming");
    let mut widening = NamingWidening::default();
    let scope = global_scope(db, file);
    let table = place_table(db, scope);
    let specnamed = specnamed_hooks(db, file);
    let module = parsed_module(db, file.python_file(db)).load(db);
    let in_stub = file.file(db).is_stub(db);
    for symbol in table.symbols() {
        let name = symbol.name();
        if !super::markers::is_hook_name(name) || !symbol.is_bound() {
            continue;
        }
        let symbol_id = table.symbol_id(name);
        let bindings: Vec<Definition<'db>> = use_def_map(db, scope)
            .definitions_with_usage()
            .map(|(_, definition, _)| definition)
            .filter(|definition| {
                symbol_id.is_some()
                    && definition.place(db).as_symbol() == symbol_id
                    && definition.kind(db).category(in_stub, &module).is_binding()
            })
            .collect();
        let (definitions, surely) =
            match bindings.iter().find(|binding| binds_surely(db, **binding)) {
                Some(binding) => (vec![*binding], true),
                None => (bindings, false),
            };
        // a function a `hookimpl(specname=...)` decorator registers is read under that name
        let definitions = definitions
            .into_iter()
            .filter(|definition| specnamed.implementing_any().all(|hook| hook != *definition));
        hooks_naming(
            db,
            definitions,
            hook_specification(db, file, name),
            Some(name),
            surely,
            &mut widening,
        );
    }
    for (hook, definition) in specnamed.named() {
        hooks_naming(
            db,
            [definition],
            hook.and_then(|hook| hook_specification(db, file, hook)),
            hook,
            binds_surely(db, definition),
            &mut widening,
        );
    }
    widening.finish();
    widening
}

/// what the hooks of the plugin class `class`, a class or an instance of one, may add to the
/// naming options. a base that is not statically known may bind any hook, which is a write that
/// is not read, reported at the class where it is in a module that is checked
#[salsa::tracked(returns(ref), heap_size = ruff_memory_usage::heap_size)]
fn class_hooks_naming<'db>(db: &'db dyn Db, class: ClassLiteral<'db>) -> NamingWidening<'db> {
    let _home = super::project::HomeComputation::enter("pytest::nodes::class_hooks_naming");
    let file = class.program_file(db);
    let mut widening = NamingWidening::default();
    let unread_class = |widening: &mut NamingWidening<'db>| {
        widening.record_unread(UnreadNamingWrite {
            file,
            range: class.header_range(db),
            unread: UnreadNaming::PluginClass,
        });
    };
    let mut names: Vec<Name> = Vec::new();
    for base in class.iter_mro(db) {
        let base = match base {
            ClassBase::Class(base) if base.is_object(db) => continue,
            ClassBase::Class(base) => base,
            ClassBase::Protocol | ClassBase::Generic | ClassBase::TypedDict(_) => continue,
            ClassBase::Any | ClassBase::Dynamic(_) | ClassBase::Divergent(_) => {
                unread_class(&mut widening);
                continue;
            }
        };
        let Some((base, _)) = base.static_class_literal_and_specialization(db) else {
            unread_class(&mut widening);
            continue;
        };
        for symbol in place_table(db, base.body_scope(db)).symbols() {
            if super::markers::is_hook_name(symbol.name())
                && symbol.is_bound()
                && !names.contains(symbol.name())
            {
                names.push(symbol.name().clone());
            }
        }
    }
    for name in names {
        let Some(definitions) = class_hook_definitions(db, class, &name) else {
            unread_class(&mut widening);
            continue;
        };
        let surely = matches!(definitions[..], [definition] if binds_surely(db, definition));
        // a method a `hookimpl(specname=...)` decorator registers is registered under a hook
        // whose name is not read
        let (specnamed, definitions): (Vec<_>, Vec<_>) = definitions
            .into_iter()
            .partition(|definition| may_be_specnamed(db, *definition));
        hooks_naming(
            db,
            definitions,
            hook_specification(db, file, &name),
            Some(&name),
            surely,
            &mut widening,
        );
        hooks_naming(db, specnamed, None, None, surely, &mut widening);
    }
    widening.finish();
    widening
}

/// whether pytest is installed where `program` runs: its configuration's module resolves to a
/// module with a source, which is what a run imports
pub(super) fn pytest_is_installed<'db>(db: &'db dyn Db, program: Program<'db>) -> bool {
    resolve_real_module_confident(
        db,
        program.resolver_environment(db),
        &KnownModule::PytestConfig.name(),
    )
    .is_some_and(|module| module.is_known(db, KnownModule::PytestConfig))
}

/// what the hooks of the sessions that collect the project's tests may add to the naming options
/// pytest collects tests by (see [`NamingWidening`]), and the writes they make that are not read:
/// those of every `conftest.py` of the directories a run looks in, and of the plugins of the
/// sessions of each of those, of every module the configuration names as a test module and of a
/// module of each directory a run starts in, whose sessions load the `conftest.py` files above it,
/// pytest's own left out, and of the plugins their hooks register before pytest collects. the
/// directories the project excludes from its source are not read (see [`WalkedTree::Source`]).
/// nothing where pytest is not installed, which runs no hook
///
/// a pattern among these names only the modules, classes and functions it is added for before
/// pytest collects them, in every run that collects them (see [`module_naming`])
pub(super) fn naming_widening<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
) -> &'db NamingWidening<'db> {
    super::project::assert_outside_home("pytest::nodes::naming_widening");
    naming_widening_query(db, program)
}

/// see [`naming_widening`]
#[salsa::tracked(returns(ref), heap_size = ruff_memory_usage::heap_size)]
fn naming_widening_query<'db>(db: &'db dyn Db, program: Program<'db>) -> NamingWidening<'db> {
    let mut widening = NamingWidening::default();
    if !pytest_is_installed(db, program) {
        return widening;
    }
    let mut scopes: FxIndexSet<PluginScope<'db>> = FxIndexSet::default();
    let mut modules: FxIndexSet<ProgramFile<'db>> = FxIndexSet::default();
    walked_files(db, program, WalkedTree::Source, |files| {
        scopes.extend(
            files
                .conftests
                .iter()
                .map(|conftest| PluginScope::Module(*conftest)),
        );
        // the plugins of a `conftest.py`'s sessions, as `-p` in `addopts` loads, are those of the
        // modules beside it, which may be modules only such a plugin names
        modules.extend(files.conftests.iter().chain(&files.test_modules).copied());
        // a run loads the `conftest.py` files above the directory it starts in, which apply to
        // every module below it, though none may be a test module but by a pattern they add
        modules.extend(files.test_modules.first().or(files.others.first()).copied());
    });
    for module in &modules {
        scopes.extend(module_hook_scopes(db, *module));
    }
    // a plugin only a `pytest_plugins` the checker cannot tell pytest reads names is not
    // registered on every run
    for module in &modules {
        for session in session_plugins(db, *module) {
            for listing in session.unsure_listings() {
                if !session
                    .registered_before_import()
                    .chain(session.registered_at_import())
                    .any(|registered| registered == listing.plugin)
                    && scope_hooks_naming(db, listing.plugin)
                        .written_sites()
                        .next()
                        .is_some()
                {
                    widening.record_unread(UnreadNamingWrite {
                        file: listing.file,
                        range: listing.range,
                        unread: UnreadNaming::Registration,
                    });
                }
            }
        }
    }
    let (scopes, unread_registrations) = with_registered_and_unread(
        db,
        scopes.into_iter().collect(),
        Registering::BeforeCollection,
    );
    for write in unread_registrations {
        widening.record_unread(write);
    }
    for scope in scopes {
        widening.merge(scope_hooks_naming(db, scope));
    }
    widening
}

/// what the hooks of the plugin `scope` may add to the naming options
fn scope_hooks_naming<'db>(db: &'db dyn Db, scope: PluginScope<'db>) -> &'db NamingWidening<'db> {
    match scope {
        PluginScope::Module(file) => module_hooks_naming(db, file),
        PluginScope::Class(class) => class_hooks_naming(db, class),
    }
}

/// the patterns the hooks of `module`'s sessions add to the naming options that pytest has added
/// by the time it collects `module`, in every run that collects it: what each session's plugins
/// that it registers before it imports the module add in the hooks it calls as it registers them
/// (see [`PRE_COLLECTION_HOOKS`]), and what the plugins of the module's own `pytest_plugins` add to
/// `python_classes` and `python_functions`, which pytest reads once it has imported the module
///
/// those plugins are the session's `conftest.py` files, in the module's directory and those above
/// it, which pytest loads before it collects anything in a directory (`pytest_make_collect_report`
/// of a `Directory`), and the plugins it registers before the module is imported, with those their
/// hooks register (see [`SessionPlugins::registered_before_import`]), pytest's own left out. a
/// `conftest.py` of another directory may be loaded only after the module is collected
#[salsa::tracked(returns(ref), heap_size = ruff_memory_usage::heap_size)]
fn module_naming<'db>(db: &'db dyn Db, module: ProgramFile<'db>) -> NamingPatterns {
    let _home = super::project::HomeComputation::enter("pytest::nodes::module_naming");
    let registered = |scopes: Vec<PluginScope<'db>>| {
        let scopes = scopes
            .into_iter()
            .filter(|scope| !is_pytests_own_scope(db, *scope))
            .collect();
        with_registered_and_unread(db, scopes, Registering::BeforeCollection).0
    };
    let mut every: Option<NamingPatterns> = None;
    for session in session_plugins(db, module) {
        let mut patterns = NamingPatterns::default();
        let before_import = registered(session.registered_before_import().collect());
        for scope in &before_import {
            patterns.merge(&scope_hooks_naming(db, *scope).patterns);
        }
        for scope in registered(session.registered_at_import().collect()) {
            if !before_import.contains(&scope) {
                patterns.merge_after_import(&scope_hooks_naming(db, scope).patterns);
            }
        }
        match &mut every {
            Some(every) => every.intersect(&patterns),
            None => every = Some(patterns),
        }
    }
    every.unwrap_or_default()
}

/// whether `name` names a function, or a class, of `module` by a pattern a hook adds to
/// `python_functions`, or `python_classes`, before pytest collects it (see [`module_naming`])
fn widened_name<'db>(
    db: &'db dyn Db,
    module: ProgramFile<'db>,
    name: &str,
    kind: NameKind,
) -> bool {
    let added = |patterns: &NamingPatterns| match kind {
        NameKind::Function => patterns.functions.may_name(name),
        NameKind::Class => patterns.classes.may_name(name),
    };
    added(&naming_widening(db, module.program(db)).patterns) && added(module_naming(db, module))
}

/// whether pytest may collect tests from `file`, a module its configuration's `python_files` does
/// not name, by a pattern a hook adds to it before pytest collects it (see [`module_naming`]),
/// where it does not set a falsy `__test__`
fn is_widened_test_file<'db>(db: &'db dyn Db, file: ProgramFile<'db>) -> bool {
    naming_widening(db, file.program(db))
        .patterns
        .files
        .may_name_file(db, file)
        && module_naming(db, file).files.may_name_file(db, file)
        && !sets_falsy_test_flag(db, file)
}

/// the plugins a module registers while pytest runs, through a `register` of pluggy's
/// `PluginManager`, as `config.pluginmanager.register(Plugin())` in a `pytest_configure` does
#[derive(Debug, Default, Clone, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
struct RuntimeRegistrations<'db> {
    /// the classes of the plugins registered, a class itself or an instance of one
    classes: Box<[ClassLiteral<'db>]>,
    /// those of `classes` that may not be registered each time the hook runs, each with where
    /// that is decided: the registration, or the call or the binding of the hook that may not
    /// make it (see [`calls_on_every_way`] and [`binds_surely`])
    uncertain: Box<[(ClassLiteral<'db>, RegistrationSite<'db>)]>,
    /// where one registered is neither, and so has hooks that are not read, is registered: the
    /// first such call found
    unreadable: Option<RegistrationSite<'db>>,
}

/// the plugins a module registers while pytest runs (see [`runtime_registrations`])
#[derive(Debug, Default, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
struct ModuleRegistrations<'db> {
    /// those its hooks register
    any: RuntimeRegistrations<'db>,
    /// those the hooks pytest calls as it registers the module register (see
    /// [`PRE_COLLECTION_HOOKS`])
    before_collection: RuntimeRegistrations<'db>,
}

/// the call of `register` at `range` of `file` (see [`RuntimeRegistrations`])
#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash, get_size2::GetSize, salsa::SalsaValue)]
struct RegistrationSite<'db> {
    file: ProgramFile<'db>,
    range: TextRange,
}

impl<'db> RuntimeRegistrations<'db> {
    /// registers `class`, on every run where `uncertain` is `None`, and otherwise in some runs
    /// alone, as decided at the site it holds
    fn add_class(&mut self, class: ClassLiteral<'db>, uncertain: Option<RegistrationSite<'db>>) {
        let known = self.classes.contains(&class);
        if !known {
            let mut classes = std::mem::take(&mut self.classes).into_vec();
            classes.push(class);
            self.classes = classes.into_boxed_slice();
        }
        match uncertain {
            None => {
                if self.uncertain_site(class).is_some() {
                    let mut kept = std::mem::take(&mut self.uncertain).into_vec();
                    kept.retain(|(registered, _)| *registered != class);
                    self.uncertain = kept.into_boxed_slice();
                }
            }
            Some(site) if !known => {
                let mut kept = std::mem::take(&mut self.uncertain).into_vec();
                kept.push((class, site));
                self.uncertain = kept.into_boxed_slice();
            }
            Some(_) => {}
        }
    }

    /// where it is decided that `class` may not be registered each time the hook runs, `None`
    /// when it is
    fn uncertain_site(&self, class: ClassLiteral<'db>) -> Option<RegistrationSite<'db>> {
        self.uncertain
            .iter()
            .find(|(registered, _)| *registered == class)
            .map(|(_, site)| *site)
    }

    /// registers what `other` registers, each time it runs where `uncertain` is `None`, and
    /// otherwise in some runs alone, as decided at the site it holds
    fn add(&mut self, other: &Self, uncertain: Option<RegistrationSite<'db>>) {
        if self.unreadable.is_none() {
            self.unreadable = other.unreadable;
        }
        for class in &other.classes {
            self.add_class(*class, uncertain.or_else(|| other.uncertain_site(*class)));
        }
    }
}

/// the plugins `file` registers while pytest runs (see [`ModuleRegistrations`]): those the hooks it
/// binds at module level register when pytest calls them, a function a `hookimpl(specname=...)`
/// decorator registers under a hook among them (see [`function_registrations`])
#[salsa::tracked(returns(ref), heap_size = ruff_memory_usage::heap_size)]
fn runtime_registrations<'db>(db: &'db dyn Db, file: ProgramFile<'db>) -> ModuleRegistrations<'db> {
    let _home = super::project::HomeComputation::enter("pytest::nodes::runtime_registrations");
    let mut found = ModuleRegistrations::default();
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
    let specnamed = specnamed_hooks(db, file);
    // each function with the name of the hook pytest registers it under, where it is known
    let mut hooks: Vec<(Definition<'db>, Option<&Name>)> = specnamed
        .named()
        .map(|(hook, definition)| (definition, hook))
        .collect();
    for (symbol, bindings) in use_def_map(db, scope).all_end_of_scope_symbol_bindings() {
        let name = table.symbol(symbol).name();
        if !binds_symbol(db, hookspec, name) {
            continue;
        }
        for binding in bindings {
            if let ty_python_core::definition::DefinitionState::Defined(definition) =
                binding.binding
                && !hooks.iter().any(|(hook, _)| *hook == definition)
            {
                hooks.push((definition, Some(name)));
            }
        }
    }
    let module = parsed_module(db, file.python_file(db)).load(db);
    for (hook, name) in hooks {
        let spec = name.and_then(|name| hook_specification(db, file, name));
        let registrations = function_registrations(db, hook, spec);
        found.any.add(registrations, None);
        if name.is_some_and(is_pre_collection_hook) {
            // what pytest reads may be another binding of the hook's name
            let uncertain =
                (!registrations.classes.is_empty() && !binds_surely(db, hook)).then(|| {
                    RegistrationSite {
                        file,
                        range: hook.focus_range(db, &module).range(),
                    }
                });
            found.before_collection.add(registrations, uncertain);
        }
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
/// `spec`, says. a registration is made each time the function runs where the call making it is
/// (see [`calls_on_every_way`]), and the function the call of a function that makes one calls is
/// the only one it may call (see [`calls_alone`])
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
        /// the calls the function makes each time it runs (see [`calls_on_every_way`])
        made: FxHashSet<TextRange>,
        found: RuntimeRegistrations<'db>,
    }

    impl<'db> Calls<'db, '_> {
        /// where `call` is, where it may not be made each time the function runs
        fn uncertainty(&self, call: TextRange) -> Option<RegistrationSite<'db>> {
            (!self.made.contains(&call)).then(|| RegistrationSite {
                file: self.function.program_file(self.db),
                range: call,
            })
        }

        /// registers a plugin of the type `plugin`: a class, or an instance of one, at `call`
        fn add_plugin(&mut self, plugin: Type<'db>, call: TextRange) {
            let uncertain = self.uncertainty(call);
            match plugin {
                Type::ClassLiteral(class) => self.found.add_class(class, uncertain),
                plugin if !plugin.is_dynamic() => match plugin.nominal_class(self.db, &self.env) {
                    Some(class) => self
                        .found
                        .add_class(class.class_literal(self.db), uncertain),
                    None => self.unreadable(call),
                },
                _ => self.unreadable(call),
            }
        }

        /// registers a plugin at `call` that is not read
        fn unreadable(&mut self, call: TextRange) {
            if self.found.unreadable.is_none() {
                self.found.unreadable = Some(RegistrationSite {
                    file: self.function.program_file(self.db),
                    range: call,
                });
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
                            let uncertain = self.uncertainty(call.range());
                            self.found.add_class(class, uncertain);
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
                                    self.add_plugin(*plugin, call.range());
                                }
                            }
                            Some(plugin) => self.add_plugin(plugin, call.range()),
                            None => self.unreadable(call.range()),
                        }
                    }
                } else {
                    // the functions it calls are read through what their names resolve to, which
                    // types nothing
                    let mut visited = FxHashSet::default();
                    let callees = resolved_values(self.db, self.scope, &call.func, &mut visited);
                    for value in &callees {
                        if let Resolved::Definition(callee) = value
                            && matches!(callee.kind(self.db), DefinitionKind::Function(_))
                            && !super::is_standard_library(self.db, callee.program_file(self.db))
                        {
                            let registered = function_registrations(self.db, *callee, None);
                            if registered.classes.is_empty() {
                                self.found.add(registered, None);
                                continue;
                            }
                            let uncertain = self.uncertainty(call.range()).or_else(|| {
                                (!calls_alone(self.db, self.scope, &call.func, &callees)).then(
                                    || RegistrationSite {
                                        file: self.function.program_file(self.db),
                                        range: call.range(),
                                    },
                                )
                            });
                            self.found.add(registered, uncertain);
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
    let index = semantic_index(db, file);
    // pluggy calls a generator function or a coroutine function that is a hook without running
    // its body
    let made = if node.is_async
        || index
            .node_scope(NodeWithScopeRef::Function(node))
            .is_generator_function(index)
    {
        FxHashSet::default()
    } else {
        calls_on_every_way(&node.body)
    };
    let mut calls = Calls {
        db,
        env: ProgramEnvironment::from_file(file),
        manager,
        function,
        node,
        spec,
        typing: None,
        scope: index
            .node_scope(NodeWithScopeRef::Function(node))
            .to_scope_id(db, file),
        made,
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
    // a namespace package has no file, so it holds nothing but its submodules
    if let Some(file) = resolved.file(db)
        && let Some(resolution) = crate::place::definitions::definitions_for_module_global(
            db,
            ProgramFile::new(db, file, importing.program(db)),
            name,
        )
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
    let widens_files = !naming_widening(db, program).patterns.files.is_empty();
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
            for start_path in testpath_starts(db, invocation, &paths) {
                let Ok(start) = system_path_to_directory(db, &start_path) else {
                    continue;
                };
                let files =
                    collected_files(db, program, start, norecursedirs.clone(), WalkedTree::Whole);
                let mut found: Vec<ProgramFile<'db>> = files.test_modules.to_vec();
                // a module the configuration does not name is collected where a hook names it
                if widens_files && !db.is_excluded_directory(&start_path) {
                    let source = collected_files(
                        db,
                        program,
                        start,
                        norecursedirs.clone(),
                        WalkedTree::Source,
                    );
                    found.extend(
                        source
                            .others
                            .iter()
                            .copied()
                            .filter(|file| is_widened_test_file(db, *file)),
                    );
                }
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
    /// the modules it collects tests from, by the configuration's `python_files`
    test_modules: Box<[ProgramFile<'db>]>,
    /// the other modules it finds, which a pattern a hook adds to `python_files` may name. only
    /// a walk of the [`WalkedTree::Source`] finds them
    others: Box<[ProgramFile<'db>]>,
    /// the `conftest.py` files of the directories it looks in
    conftests: Box<[ProgramFile<'db>]>,
}

/// which of the directories pytest looks in a walk reads
#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash, get_size2::GetSize)]
enum WalkedTree {
    /// every one of them
    Whole,
    /// those the project does not exclude from its source (see [`Db::is_excluded_directory`]),
    /// read for what the hooks of the project's sessions add to the naming options and for the
    /// modules only such a pattern names. it is read for every module of a project where pytest
    /// is installed, as any module may be such a test module, so a directory it leaves out is one
    /// whose writes change nothing the checker answers
    Source,
}

/// the files pytest collects below `directory` in `tree`, at any depth, leaving out the
/// directories pytest does not look in: a virtual environment, and those `norecursedirs` names,
/// as `_pytest.pathlib.fnmatch_ex` matches them. with `norecursedirs` not known, only the
/// virtual environments are left out
fn collected_files<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
    directory: File,
    norecursedirs: Option<Patterns>,
    tree: WalkedTree,
) -> &'db CollectedFiles<'db> {
    super::project::assert_outside_home("pytest::nodes::collected_files");
    collected_files_query(db, program, directory, norecursedirs, tree)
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
    tree: WalkedTree,
) -> CollectedFiles<'db> {
    let mut modules = Vec::new();
    let mut others = Vec::new();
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
                || (tree == WalkedTree::Source && db.is_excluded_directory(&child))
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
            let below = collected_files(db, program, subdirectory, norecursedirs.clone(), tree);
            modules.extend(below.test_modules.iter().copied());
            others.extend(below.others.iter().copied());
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
            } else if tree == WalkedTree::Source {
                others.push(file);
            }
        }
    }
    CollectedFiles {
        test_modules: modules.into_boxed_slice(),
        others: others.into_boxed_slice(),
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
    let widening = &naming_widening(db, program).patterns;
    match kind {
        NameKind::Function => {
            conventions.may_collect_function_name(name) || widening.functions.may_name(name)
        }
        NameKind::Class => {
            conventions.may_collect_class_name(name) || widening.classes.may_name(name)
        }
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
                        Collected::Class(class) => (class_collection_kind_named(
                            db,
                            class,
                            is_class_name,
                            CollectionReading::Check,
                        ) == Some(PytestTestKind::Pytest))
                        .then_some(class),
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
