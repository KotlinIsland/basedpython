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
use rustc_hash::{FxHashMap, FxHashSet};
use ty_module_resolver::{ImportingFile, ModuleName, resolve_real_module};
use ty_python_core::definition::{Definition, DefinitionKind};
use ty_python_core::scope::{NodeWithScopeRef, ScopeId};
use ty_python_core::{
    Program, ProgramFile, global_scope, place_table, semantic_index, use_def_map,
};

use super::arguments::decorators_may_mark;
use super::closure::{ANYIO_BACKEND, MarkUses, mark_usefixtures, pytestmark_usefixtures};
use super::collection::{
    PytestTestKind, class_collection_kind, collection_conventions, fnmatch,
    is_excluded_test_function, is_pytest_test_file,
};
use super::config::{project_root, pytest_configurations};
use super::fixtures::{
    FixtureSearchScope, autouse_fixtures, declared_parameter_names, enclosing_classes,
    fixture_declaration, fixture_name_candidates, scope_autouse_fixtures, unread_fixtures,
};
use super::generated::{AddedFixtureNames, HookEffects, class_hook_effects, module_hook_effects};
use super::plugins::{ITEM_HOOK, PluginScope, SessionPlugins, implements_hook, session_plugins};
use super::{COLLECTED_EXTENSIONS, decorator_direct_names, searched_conftests};
use crate::Db;
use crate::place::definitions::DefinitionResolution;
use crate::types::infer::original_class_type;
use crate::types::{ClassBase, ProgramEnvironment, Type, binding_type, may_exist_at_runtime};

/// a node pytest collects tests under
#[derive(Debug, Clone, Eq, PartialEq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct CollectionNode<'db> {
    /// the test module
    pub(super) module: ProgramFile<'db>,
    /// the classes, innermost first, empty for a test of the module itself
    pub(super) classes: Box<[Definition<'db>]>,
}

/// the names a `parametrize` mark of a test may pass to it directly
#[derive(Debug, Clone, Default, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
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
    pub(super) node: CollectionNode<'db>,
    /// the functions collected, by the definitions of their `def`s
    tests: Box<[Definition<'db>]>,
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
}

/// the tests pytest collects from `file`, a module named as a test module, under each node
///
/// reading a binding that is not a `def`, a `class` or an import infers it, which may infer the
/// body of a test whose requests are looked up among these very nodes. a module that collects
/// nothing is the fixpoint's start
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _| ModuleCollection::default(),
    heap_size = ruff_memory_usage::heap_size,
)]
pub(super) fn module_collection<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
) -> ModuleCollection<'db> {
    if !is_pytest_test_file(db, file) {
        return ModuleCollection::default();
    }
    let mut collector = Collector {
        db,
        module: file,
        nodes: Vec::new(),
    };
    let scope = global_scope(db, file);
    let table = place_table(db, scope);
    let mut module_node = PendingNode::default();
    for (symbol, bindings) in use_def_map(db, scope).all_end_of_scope_symbol_bindings() {
        let name = table.symbol(symbol).name();
        let resolution = DefinitionResolution::from_bindings(db, bindings);
        collector.collect_attribute(&mut module_node, &[], name, resolution.definitions());
    }
    collector.finish(module_node, Box::default());
    ModuleCollection {
        nodes: collector.nodes.into_boxed_slice(),
    }
}

/// the tests of a node, as the collector finds them
#[derive(Default)]
struct PendingNode<'db> {
    tests: Vec<Definition<'db>>,
}

struct Collector<'db> {
    db: &'db dyn Db,
    module: ProgramFile<'db>,
    nodes: Vec<NodeTests<'db>>,
}

impl<'db> Collector<'db> {
    /// collects what the attribute `name` of a module or class, bound by `bindings`, gives the node
    /// `node`, whose classes are `classes`
    fn collect_attribute(
        &mut self,
        node: &mut PendingNode<'db>,
        classes: &[Definition<'db>],
        name: &Name,
        bindings: &[Definition<'db>],
    ) {
        let db = self.db;
        let conventions = collection_conventions(db, self.module);
        let is_function_name = conventions.collects_function_name(name);
        let is_class_name = conventions.collects_class_name(name);
        if !is_function_name && !is_class_name {
            return;
        }
        let mut values = Vec::new();
        for binding in bindings {
            if may_exist_at_runtime(db, *binding) {
                collected_values(db, *binding, &mut FxHashSet::default(), &mut values);
            }
        }
        for value in values {
            match value {
                Collected::Function(function) if is_function_name => {
                    if fixture_declaration(db, function).is_none()
                        && !is_excluded_test_function(db, function)
                        && !node.tests.contains(&function)
                    {
                        node.tests.push(function);
                    }
                }
                Collected::Class(class) if is_class_name => {
                    // a class pytest finds again inside itself, through a nested class bound to
                    // one that encloses it, is not collected again
                    if !classes.contains(&class)
                        && class_collection_kind(db, class, name) == Some(PytestTestKind::Pytest)
                    {
                        self.collect_class(class, classes);
                    }
                }
                Collected::Function(_) | Collected::Class(_) => {}
            }
        }
    }

    /// collects the tests of `class`, found inside the classes `outer`, innermost first
    fn collect_class(&mut self, class: Definition<'db>, outer: &[Definition<'db>]) {
        let db = self.db;
        let classes: Box<[Definition<'db>]> = std::iter::once(class)
            .chain(outer.iter().copied())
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
            .filter_map(|base| base.static_class_literal(db))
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
                self.collect_attribute(&mut node, &classes, name, resolution.definitions());
            }
        }
        self.finish(node, classes);
    }

    fn finish(&mut self, node: PendingNode<'db>, classes: Box<[Definition<'db>]>) {
        if node.tests.is_empty() {
            return;
        }
        self.nodes.push(NodeTests {
            node: CollectionNode {
                module: self.module,
                classes,
            },
            tests: node.tests.into_boxed_slice(),
        });
    }
}

/// the names the `parametrize` marks of the tests collected under the node at `position` among
/// the nodes of `module` may pass them directly
///
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _, _| DirectNames { any: true, names: Box::default() },
    heap_size = ruff_memory_usage::heap_size,
)]
fn node_direct_names<'db>(
    db: &'db dyn Db,
    module: ProgramFile<'db>,
    position: usize,
) -> DirectNames {
    let env = ProgramEnvironment::from_file(module);
    let mut names: Vec<Name> = Vec::new();
    for test in module_collection(db, module)
        .nodes
        .get(position)
        .into_iter()
        .flat_map(|node| &node.tests)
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
    out: &mut Vec<Collected<'db>>,
) {
    if !visited.insert(binding) {
        return;
    }
    let module = parsed_module(db, binding.python_file(db)).load(db);
    match binding.kind(db) {
        DefinitionKind::Function(_) => out.push(Collected::Function(binding)),
        DefinitionKind::Class(_) => out.push(Collected::Class(binding)),
        // a module is neither
        DefinitionKind::Import(_) => {}
        DefinitionKind::ImportFrom(import) => {
            let imported = import.alias(&module).name.id.clone();
            follow_import(db, binding, import.import(&module), &imported, visited, out);
        }
        DefinitionKind::StarImport(import) => {
            let Some(symbol) = binding.place(db).as_symbol() else {
                return;
            };
            let imported = place_table(db, binding.scope(db))
                .symbol(symbol)
                .name()
                .clone();
            follow_import(db, binding, import.import(&module), &imported, visited, out);
        }
        DefinitionKind::Assignment(assignment)
            if holds_no_function_or_class(assignment.value(&module)) => {}
        DefinitionKind::AnnotatedAssignment(assignment)
            if assignment
                .value(&module)
                .is_none_or(holds_no_function_or_class) => {}
        _ => out.extend(collected_by_type(db, binding).iter().copied()),
    }
}

/// pushes onto `out` what `from ... import imported` binds, read off the module it imports from
fn follow_import<'db>(
    db: &'db dyn Db,
    binding: Definition<'db>,
    import: &ast::StmtImportFrom,
    imported: &Name,
    visited: &mut FxHashSet<Definition<'db>>,
    out: &mut Vec<Collected<'db>>,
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
        let resolution = DefinitionResolution::from_bindings(
            db,
            use_def_map(db, scope).end_of_scope_symbol_bindings(symbol),
        );
        for source in resolution.definitions() {
            if may_exist_at_runtime(db, *source) {
                collected_values(db, *source, visited, out);
            }
        }
    }
}

/// whether the value of an assignment is certainly neither a function nor a class, by its form
fn holds_no_function_or_class(value: &ast::Expr) -> bool {
    value.is_literal_expr()
        || matches!(
            value,
            ast::Expr::FString(_)
                | ast::Expr::Dict(_)
                | ast::Expr::List(_)
                | ast::Expr::Set(_)
                | ast::Expr::Tuple(_)
                | ast::Expr::ListComp(_)
                | ast::Expr::SetComp(_)
                | ast::Expr::DictComp(_)
                | ast::Expr::Generator(_)
                | ast::Expr::Compare(_)
        )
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
    let ty = binding_type(db, binding);
    let elements = match ty {
        Type::Union(union) => union.elements(db).to_vec(),
        ty => vec![ty],
    };
    elements
        .into_iter()
        .filter_map(|element| match element {
            Type::FunctionLiteral(function) => Some(Collected::Function(function.definition(db))),
            Type::BoundMethod(method) => method
                .function(db)
                .map(|function| Collected::Function(function.definition(db))),
            Type::ClassLiteral(class) => class
                .as_static()
                .map(|class| Collected::Class(class.definition(db))),
            _ => None,
        })
        .collect()
}

/// every test module of the project and the nodes its tests are collected under, with an index of
/// which nodes collect each test and which see each class
#[derive(Debug, Default, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct ProjectCollection<'db> {
    /// the test modules, in the order they are found
    modules: Box<[ProgramFile<'db>]>,
    /// the nodes that collect each function
    tests: FxHashMap<Definition<'db>, Box<[CollectionNode<'db>]>>,
    /// for each class, the nodes collected under a class whose hierarchy holds it, by module and
    /// position among the module's nodes
    seeing: FxHashMap<Definition<'db>, Box<[(ProgramFile<'db>, usize)]>>,
}

/// the tests of every test module below the project's first-party roots (see
/// [`ProjectCollection`])
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _| ProjectCollection::default(),
    heap_size = ruff_memory_usage::heap_size,
)]
pub(super) fn project_collection<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
) -> ProjectCollection<'db> {
    let mut modules: Vec<ProgramFile<'db>> = Vec::new();
    for root in program.search_paths(db).first_party_roots() {
        for (start, norecursedirs) in walks(db, program, root) {
            let Ok(start) = system_path_to_directory(db, &start) else {
                continue;
            };
            for module in test_modules(db, program, start, norecursedirs) {
                if !modules.contains(module) {
                    modules.push(*module);
                }
            }
        }
    }

    let mut tests: FxHashMap<Definition<'db>, Vec<CollectionNode<'db>>> = FxHashMap::default();
    let mut seeing: FxHashMap<Definition<'db>, Vec<(ProgramFile<'db>, usize)>> =
        FxHashMap::default();
    for module in &modules {
        for (position, node) in module_collection(db, *module).nodes.iter().enumerate() {
            for test in &node.tests {
                let nodes = tests.entry(*test).or_default();
                if !nodes.contains(&node.node) {
                    nodes.push(node.node.clone());
                }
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
        .map(|(test, nodes)| (test, nodes.into_boxed_slice()))
        .collect();
    tests.shrink_to_fit();
    let mut seeing: FxHashMap<_, Box<[_]>> = seeing
        .into_iter()
        .map(|(class, nodes)| (class, nodes.into_boxed_slice()))
        .collect();
    seeing.shrink_to_fit();
    ProjectCollection {
        modules: modules.into_boxed_slice(),
        tests,
        seeing,
    }
}

/// the classes of the hierarchy of `class` the checker can see
fn visible_hierarchy<'db>(db: &'db dyn Db, class: Definition<'db>) -> Vec<Definition<'db>> {
    original_class_type(db, class)
        .into_iter()
        .flat_map(|class| class.iter_mro(db))
        .filter_map(ClassBase::into_class)
        .filter(|base| !base.is_object(db))
        .filter_map(|base| base.static_class_literal(db))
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

/// the directories a run of pytest from `root` with no path given looks in for tests, each with
/// the `norecursedirs` it leaves out below them, `None` when those are not known, for every
/// configuration the run may use
///
/// a run from the directory of its configuration file looks in the configuration's `testpaths`
/// that exist, when it gives any (`Config._decide_args`), and otherwise in `root`. a `testpaths`
/// entry that is a `glob` pattern has the run look in what it matches, which here is taken to be
/// anywhere below `root`
fn walks<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
    root: &SystemPath,
) -> Vec<(SystemPathBuf, Option<Patterns>)> {
    let mut walks = Vec::new();
    for configuration in pytest_configurations(db, root, project_root(db, program, root)) {
        let options = configuration.options;
        let norecursedirs: Option<Patterns> = match options {
            Some(options) => options
                .norecursedirs
                .values(&DEFAULT_NORECURSEDIRS)
                .map(|values| values.into_iter().map(Box::from).collect()),
            None => Some(DEFAULT_NORECURSEDIRS.into_iter().map(Box::from).collect()),
        };
        let testpaths = options
            .filter(|_| configuration.directory.as_deref() == Some(root))
            .and_then(|options| options.testpaths.values(&[]));
        let mut starts: Vec<SystemPathBuf> = Vec::new();
        match testpaths {
            Some(testpaths) if testpaths.iter().all(|path| !path.contains(['*', '?', '['])) => {
                for path in testpaths {
                    let path = root.join(path);
                    if system_path_to_directory(db, &path).is_ok() {
                        starts.push(path);
                    }
                }
            }
            _ => {}
        }
        if starts.is_empty() {
            starts.push(root.to_path_buf());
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

/// the modules pytest collects tests from below `directory`, at any depth, leaving out the
/// directories pytest does not look in: a virtual environment, and those `norecursedirs` names,
/// as `_pytest.pathlib.fnmatch_ex` matches them. with `norecursedirs` not known, only the virtual
/// environments are left out
#[allow(
    clippy::needless_pass_by_value,
    reason = "Salsa requires owned query keys, and lint expectations cannot observe diagnostics from the generated function"
)]
#[salsa::tracked(returns(deref), heap_size = ruff_memory_usage::heap_size)]
fn test_modules<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
    directory: File,
    norecursedirs: Option<Patterns>,
) -> Box<[ProgramFile<'db>]> {
    let mut modules = Vec::new();
    let FilePath::System(path) = directory.path(db) else {
        return Box::default();
    };
    let Ok(listing) = directory_listing(db, path) else {
        return Box::default();
    };
    for (name, _) in listing.iter() {
        let child = path.join(name);
        if listing.entry_is_directory(db, path, name) {
            if name == "__pycache__"
                || norecursedirs
                    .as_deref()
                    .is_some_and(|patterns| is_not_recursed_into(&child, patterns))
                || directory_listing(db, &child)
                    .is_ok_and(|listing| listing.file_type("pyvenv.cfg").is_some())
            {
                continue;
            }
            let Ok(subdirectory) = system_path_to_directory(db, &child) else {
                continue;
            };
            modules.extend(
                test_modules(db, program, subdirectory, norecursedirs.clone())
                    .iter()
                    .copied(),
            );
        } else if child
            .extension()
            .is_some_and(|extension| COLLECTED_EXTENSIONS.contains(&extension))
            && let Ok(file) = system_path_to_file(db, &child)
        {
            let file = ProgramFile::new(db, file, program);
            if is_pytest_test_file(db, file) {
                modules.push(file);
            }
        }
    }
    modules.into_boxed_slice()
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
/// other node of the project that collects it, or may collect a test that is not known
#[salsa::tracked(
    returns(deref),
    cycle_initial = |db, _, _, test: Definition<'db>| Box::new([home_node(db, test)]),
    heap_size = ruff_memory_usage::heap_size,
)]
pub(super) fn test_nodes<'db>(
    db: &'db dyn Db,
    test: Definition<'db>,
) -> Box<[CollectionNode<'db>]> {
    let mut nodes = vec![home_node(db, test)];
    let project = project_collection(db, test.program_file(db).program(db));
    for node in project.tests.get(&test).into_iter().flatten() {
        if !nodes.contains(node) {
            nodes.push(node.clone());
        }
    }
    nodes.into_boxed_slice()
}

/// the node the test `test` declares is collected under where it is declared
fn home_node<'db>(db: &'db dyn Db, test: Definition<'db>) -> CollectionNode<'db> {
    CollectionNode {
        module: test.program_file(db),
        classes: enclosing_classes(db, test).collect(),
    }
}

/// the nodes a test that uses the fixture `fixture` declares may be collected under, each with the
/// names the tests collected there may have parametrized directly
///
/// those are the nodes that see the fixture, of which only those whose tests may use it (see
/// [`node_fixtures`]). a node sees a fixture of a class when it is collected under a class whose
/// hierarchy holds it, one of a `conftest.py` when it is in a test module below its directory, and
/// one of a test module when it is in that module. a node of a module that may hold the fixture
/// though it is declared elsewhere sees it too (see [`super::requesters`]). a fixture of any other
/// module is a plugin's, which any node may see
///
/// a fixture no test uses is never called, so what it is given cannot be wrong. it is looked up
/// for every node that sees it, as for a test that may come to use it, or from where it is
/// declared when no node sees it
pub(super) fn fixture_nodes<'db>(
    db: &'db dyn Db,
    fixture: Definition<'db>,
) -> Vec<(CollectionNode<'db>, DirectNames)> {
    let file = fixture.program_file(db);
    let program = file.program(db);
    let project = project_collection(db, program);
    let mut seeing: Vec<(ProgramFile<'db>, usize)> = Vec::new();

    if let Some(class) = enclosing_classes(db, fixture).next() {
        for node in project.seeing.get(&class).into_iter().flatten() {
            if !seeing.contains(node) {
                seeing.push(*node);
            }
        }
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
                None => !is_test_module || *module == file,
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
        for position in 0..module_collection(db, holder).nodes.len() {
            if !seeing.contains(&(holder, position)) {
                seeing.push((holder, position));
            }
        }
    }

    let using: Vec<(ProgramFile<'db>, usize)> = seeing
        .iter()
        .copied()
        .filter(|(module, position)| {
            node_fixtures(db, *module, *position).is_none_or(|used| used.contains(&fixture))
        })
        .collect();
    let nodes = if using.is_empty() { seeing } else { using };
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
#[salsa::tracked(
    returns(as_deref),
    cycle_initial = |_, _, _, _| None,
    heap_size = ruff_memory_usage::heap_size,
)]
fn module_autouse_names<'db>(db: &'db dyn Db, module: ProgramFile<'db>) -> Option<Box<[Name]>> {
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
/// configuration's `usefixtures` option and of the autouse fixtures that serve it, then every fixture those ask for in turn, each looked up for the
/// test (`getfixtureclosure`). here every parameter of a test or a fixture is taken to be asked for,
/// whichever decorators stand between, and a name a mark or a hook may parametrize directly is still
/// looked up among the fixtures, so these are all the fixtures the tests may use. as in
/// [`super::closure`], a hook that may make the test's item leaves them unbounded
#[salsa::tracked(
    returns(as_ref),
    cycle_initial = |_, _, _, _, _| None,
    heap_size = ruff_memory_usage::heap_size,
)]
pub(super) fn node_fixtures<'db>(
    db: &'db dyn Db,
    module: ProgramFile<'db>,
    position: usize,
) -> Option<FxHashSet<Definition<'db>>> {
    let node = module_collection(db, module).nodes.get(position)?;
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

    for test in &node.tests {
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
