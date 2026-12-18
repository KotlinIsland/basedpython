//! Models test collection for fixture resolution, parametrization, and editor test discovery.
//!
//! The model applies pytest's [naming and class rules][test-discovery] to function bindings in a
//! file, including functions exposed through assignments and imports. The names are the ones the
//! project's configuration gives (see [`CollectionConventions`]), by default:
//!
//! - Files must be named `test_*.py` or `*_test.py`.
//! - Modules and classes with a falsy `__test__` flag are excluded, as are abstract test classes.
//! - Function and method names must start with `test`. Fixtures and known property descriptors are
//!   excluded even when their names match.
//! - Subclasses of the standard-library [`unittest.TestCase`][unittest-tests] are eligible regardless
//!   of their class names or constructors. Their methods are classified as
//!   [`PytestTestKind::StdlibUnittest`], allowing consumers to distinguish them from tests that
//!   support pytest fixture injection. A `runTest` method is collected when there are no callable
//!   methods whose names start with `test`, including inherited methods.
//! - Classes that do not inherit from `unittest.TestCase` must have names starting with `Test` and
//!   inherit both `__init__` and `__new__` from `object`.
//! - The methods of a `unittest.TestCase` are named by unittest's `test` prefix, whatever the
//!   configuration says.
//!
//! Test functions must be bound at module scope or in an eligible class. Test classes must be
//! defined at module scope or nested inside an eligible class that does not inherit from
//! `unittest.TestCase`. Definitions inside functions are excluded.
//!
//! For example, in `test_example.py`:
//!
//! ```py
//! import unittest
//!
//! def test_function(): ...  # recognized as a pytest test
//! def helper(): ...  # not recognized because the name does not start with test
//! test_alias = helper  # recognized as a pytest test
//!
//! class TestGroup:
//!     def test_method(self): ...  # recognized as a pytest test
//!
//! class Example(unittest.TestCase):
//!     def test_method(self): ...  # recognized as a unittest test
//!
//! class Group:
//!     def test_method(self): ...  # not recognized because the class name lacks the Test prefix
//!
//! class TestWithCustomInit:
//!     def __init__(self): ...
//!     def test_method(self): ...  # not recognized because the class defines __init__
//! ```
//!
//! A `.by` module is a test file under the same names (`test_*.by`, `*_test.by`): it transpiles to
//! the `.py` of the same stem, and that is what pytest collects.
//!
//! There are two entry points, and two views for editors:
//!
//! - [`pytest_test_for_binding`] classifies one binding definition, returning `None` when it does
//!   not satisfy the collection rules.
//! - [`collected_pytest_tests`] is [`pytest_tests_in_file`] named and placed: each test's bound
//!   name, the classes it is collected under, and its ranges.
//! - [`pytest_tests_in_file`] applies the same classification to bindings that are still available
//!   at the end of their module or class scope, excluding bindings overwritten or deleted later in
//!   that scope. It returns the collected tests in source order.
//! - [`collected_unittest_tests`] is the same for a file another runner imports, one of
//!   `unittest`'s such as django's, which collects the methods of `unittest.TestCase` subclasses
//!   alone.
//!
//! Each [`PytestTest`] records the binding that exposes the test, its underlying function,
//! collection kind, and directly enclosing class, if any. Consequently:
//!
//! - Inheriting a test method does not produce another result for the subclass.
//! - A parametrized test function produces one result, regardless of how many parameter
//!   combinations pytest would execute. Those are its cases (see [`super::cases`]).
//! - Two aliases of the same function produce separate results under their bound names.
//!
//! [test-discovery]: https://docs.pytest.org/en/stable/explanation/goodpractices.html#conventions-for-python-test-discovery
//! [unittest-tests]: https://docs.pytest.org/en/stable/how-to/unittest.html

use ruff_db::parsed::{ParsedModuleRef, parsed_module};
use ruff_python_ast::StmtClassDef;
use ruff_python_ast::name::Name;
use ruff_text_size::{Ranged, TextRange};
use rustc_hash::FxHashSet;
use ty_python_core::definition::{Definition, DefinitionKind};
use ty_python_core::scope::{ScopeId, ScopeKind};
use ty_python_core::{ProgramFile, global_scope, place_table, semantic_index, use_def_map};

use ruff_db::system::{SystemPath, SystemPathBuf};
use ty_python_core::Program;

use super::abstractness::{Abstractness, class_abstractness};
use super::config::{
    ConfiguredOptions, ListOption, PytestConfiguration, project_root, pytest_configurations,
};
use super::marks::end_of_scope_runtime_definitions;
use super::nodes::binds_one_value;
use crate::Db;
use crate::place::definitions::DefinitionResolution;
use crate::place::{ConsideredDefinitions, Place, symbol};
use crate::types::function::FunctionType;
use crate::types::infer::{function_known_decorators, original_class_type};
use crate::types::{
    ClassBase, ClassLiteral, KnownClass, MemberLookupPolicy, ProgramEnvironment, Type,
    binding_type, definition_expression_type,
};

/// A test pytest collects from a file, as an editor names and places it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectedTest<'db> {
    /// The definition that binds the test's name.
    pub binding: Definition<'db>,
    /// The name pytest reports the test under: the name it is bound to, which for an alias is not
    /// the underlying function's.
    pub name: String,
    /// The classes pytest collects the test under, outermost first. Together with [`Self::name`]
    /// these are the `::`-separated parts of the test's node id after its file.
    pub classes: Vec<CollectedTestClass>,
    /// The whole binding: the `def`, with its decorators, or the assignment or import.
    pub full_range: TextRange,
    /// The bound name.
    pub focus_range: TextRange,
    /// Collected because its class inherits from `unittest.TestCase`, so pytest does not inject
    /// fixtures into it.
    pub is_unittest: bool,
}

/// A class a [`CollectedTest`] is collected under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectedTestClass {
    pub name: String,
    pub full_range: TextRange,
    pub focus_range: TextRange,
}

/// The tests pytest collects from `file` under its collection conventions, in source order.
///
/// Statically: nothing is imported or run, so this is what an editor can show before anyone asks
/// pytest itself.
pub fn collected_pytest_tests<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
) -> Vec<CollectedTest<'db>> {
    placed(db, file, pytest_tests_in_file(db, file))
}

/// The tests unittest's loader collects from `file` once it has imported it, in source order.
///
/// These are the test methods of the `unittest.TestCase` subclasses bound at module scope. Nothing
/// else of pytest's rules applies: which files are imported is the runner's to say, and unittest
/// reads no `__test__` flag.
pub fn collected_unittest_tests<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
) -> Vec<CollectedTest<'db>> {
    placed(db, file, unittest_tests_in_file(db, file))
}

/// `tests`, collected from `file`, as an editor names and places them.
fn placed<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    tests: &[PytestTest<'db>],
) -> Vec<CollectedTest<'db>> {
    let module = parsed_module(db, file.python_file(db)).load(db);
    tests
        .iter()
        .map(|test| {
            let mut classes = Vec::new();
            let mut enclosing = test.enclosing_class;
            while let Some(class) = enclosing {
                classes.push(CollectedTestClass {
                    name: class.name(db).unwrap_or_default(),
                    full_range: class.full_range(db, &module).range(),
                    focus_range: class.focus_range(db, &module).range(),
                });
                enclosing = match enclosing_scope(db, class) {
                    Some(EnclosingScope::Class(parent)) => Some(parent),
                    Some(EnclosingScope::Module) | None => None,
                };
            }
            classes.reverse();
            CollectedTest {
                binding: test.binding,
                name: test.binding.name(db).unwrap_or_default(),
                classes,
                full_range: test.binding.full_range(db, &module).range(),
                focus_range: test.binding.focus_range(db, &module).range(),
                is_unittest: test.kind == PytestTestKind::StdlibUnittest,
            }
        })
        .collect()
}

/// Returns the tests that pytest collects from `file` under its collection conventions.
#[salsa::tracked(returns(deref), heap_size=ruff_memory_usage::heap_size)]
pub fn pytest_tests_in_file<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
) -> Box<[PytestTest<'db>]> {
    let _home = super::project::HomeComputation::enter("pytest::collection::pytest_tests_in_file");
    if !is_pytest_test_file(db, file) {
        return Box::default();
    }

    tests_in_file(db, file, |binding| {
        pytest_test_for_binding(db, binding).cloned()
    })
}

/// Returns the tests that unittest's loader collects from `file` once it has imported it.
#[salsa::tracked(returns(deref), heap_size=ruff_memory_usage::heap_size)]
fn unittest_tests_in_file<'db>(db: &'db dyn Db, file: ProgramFile<'db>) -> Box<[PytestTest<'db>]> {
    let _home =
        super::project::HomeComputation::enter("pytest::collection::unittest_tests_in_file");
    tests_in_file(db, file, |binding| {
        test_for_binding(
            db,
            binding,
            |class| is_unittest_test_class(db, class).then_some(PytestTestKind::StdlibUnittest),
            CollectionReading::Check,
        )
        .filter(|test| test.enclosing_class.is_some())
    })
}

/// The tests among the bindings available at the end of each module or class scope of `file`.
fn tests_in_file<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    test_for_binding: impl Fn(Definition<'db>) -> Option<PytestTest<'db>>,
) -> Box<[PytestTest<'db>]> {
    let index = semantic_index(db, file);
    let module = parsed_module(db, file.python_file(db)).load(db);
    let mut tests = Vec::new();
    for scope_id in index.scope_ids() {
        let scope = scope_id.file_scope_id(db);
        if !matches!(
            index.scope(scope).kind(),
            ScopeKind::Module | ScopeKind::Class
        ) {
            continue;
        }
        for (symbol, bindings) in index
            .use_def_map(db, scope)
            .all_end_of_scope_symbol_bindings()
        {
            let name = index.place_table(scope).symbol(symbol).name();
            let resolution = DefinitionResolution::from_bindings(db, bindings);
            // a name pytest's naming does not collect is collected when its `__test__` is `True`,
            // which a function imported under it may be given where it is defined
            if !may_name_test(db, file, name)
                && assigned_test_flag(db, scope_id, name) != Some(TestFlag::Collected)
                && !resolution
                    .definitions()
                    .iter()
                    .any(|definition| matches!(definition.kind(db), DefinitionKind::ImportFrom(_)))
            {
                continue;
            }
            tests.extend(
                resolution
                    .definitions()
                    .iter()
                    .filter_map(|binding| test_for_binding(*binding)),
            );
        }
    }

    tests.sort_unstable_by_key(|test| test.binding.focus_range(db, &module).start());

    tests.into_boxed_slice()
}

/// A function that pytest collects as a test.
#[derive(Debug, Clone, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub struct PytestTest<'db> {
    binding: Definition<'db>,
    function: Definition<'db>,
    kind: PytestTestKind,
    enclosing_class: Option<Definition<'db>>,
}

impl<'db> PytestTest<'db> {
    /// Returns the definition that binds the test's collected name.
    pub fn binding(&self) -> Definition<'db> {
        self.binding
    }

    /// Returns the eligible classes enclosing the test's binding, from innermost to outermost.
    ///
    /// `module` must be the current parsed module containing the test's binding.
    pub fn enclosing_classes<'ast>(
        &self,
        db: &'db dyn Db,
        module: &'ast ParsedModuleRef,
    ) -> Vec<&'ast StmtClassDef> {
        semantic_index(db, self.binding.program_file(db))
            .ancestor_scopes(self.binding.file_scope(db))
            .filter_map(|(_, scope)| scope.node().as_class().map(|class| class.node(module)))
            .collect()
    }

    /// the definition of the function the test calls, which may be in another module than its
    /// binding
    pub(super) fn function(&self) -> Definition<'db> {
        self.function
    }

    /// Returns the collection mechanism responsible for this test.
    pub(crate) fn kind(&self) -> PytestTestKind {
        self.kind
    }
}

/// The collection mechanism responsible for a test.
#[derive(Debug, Clone, Copy, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) enum PytestTestKind {
    /// A function or method collected according to pytest's naming and class conventions.
    Pytest,
    /// A method collected because its class inherits from `unittest.TestCase`.
    StdlibUnittest,
}

/// Returns the pytest test exposed by `binding` under its file's collection conventions.
///
/// The binding can be a function declaration, assignment, or import. Its name, file, and enclosing
/// scope determine collection eligibility; the underlying function may be defined elsewhere.
/// Returns `None` for unavailable bindings, values whose function cannot be identified, fixtures,
/// and bindings that fail the naming or enclosing-class rules.
///
/// whether a function is a test depends on what its decorators evaluate to. a decorator may call a
/// function whose return type is recovered from a body that calls the test, and the test's own
/// return type is read off parameters that are fixtures only if it is a test. the fixpoint starts
/// from a binding that is not a test, as [`function_framework_role`]'s does
///
/// [`function_framework_role`]: crate::types::dedicated::role::function_framework_role
#[salsa::tracked(returns(as_ref), cycle_initial = |_, _, _, _| None)]
pub(crate) fn pytest_test_for_binding<'db>(
    db: &'db dyn Db,
    binding: Definition<'db>,
) -> Option<PytestTest<'db>> {
    let _home =
        super::project::HomeComputation::enter("pytest::collection::pytest_test_for_binding");
    pytest_test_read(db, binding, CollectionReading::Check)
}

/// [`pytest_test_for_binding`] as a body may ask it (see [`CollectionReading::Home`])
#[salsa::tracked(returns(as_ref), cycle_initial = |_, _, _, _| None)]
pub(super) fn home_pytest_test<'db>(
    db: &'db dyn Db,
    binding: Definition<'db>,
) -> Option<PytestTest<'db>> {
    let _home = super::project::HomeComputation::enter("pytest::collection::home_pytest_test");
    pytest_test_read(db, binding, CollectionReading::Home)
}

fn pytest_test_read<'db>(
    db: &'db dyn Db,
    binding: Definition<'db>,
    reading: CollectionReading,
) -> Option<PytestTest<'db>> {
    if !is_pytest_test_file(db, binding.program_file(db)) {
        return None;
    }

    test_for_binding(
        db,
        binding,
        |class| pytest_test_class_kind(db, class, reading),
        reading,
    )
}

/// how a question about pytest's collection is read
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CollectionReading {
    /// as a body may ask it, whose types may depend on the answer: whether a definition is bound
    /// once its scope has run is decided with every call before it taken to return, and a class
    /// whose abstractness is undetermined is not collected. a call that ends a module fails its
    /// import, which the check pass reports, and deciding it would infer the body of the function
    /// it calls
    Home,
    /// as the check pass and the editor read it: a call that never returns ends its scope there,
    /// and a class whose abstractness is undetermined is collected, as the items it may hold are
    /// verified
    Check,
}

impl CollectionReading {
    /// whether `definition` remains bound in its defining scope and may exist at runtime
    fn is_available(self, db: &dyn Db, definition: Definition<'_>) -> bool {
        match self {
            Self::Home => super::is_available_at_home(db, definition),
            Self::Check => super::is_available_definition(db, definition),
        }
    }

    /// whether pytest leaves a class out as abstract, where `inspect.isabstract` says
    /// `abstractness`
    const fn leaves_out(self, abstractness: Abstractness) -> bool {
        match abstractness {
            Abstractness::Abstract => true,
            Abstractness::Concrete => false,
            Abstractness::Undetermined => matches!(self, Self::Home),
        }
    }
}

/// The test `binding` exposes, where `class_kind` says which classes tests are collected under and
/// how.
fn test_for_binding<'db>(
    db: &'db dyn Db,
    binding: Definition<'db>,
    class_kind: impl Fn(Definition<'db>) -> Option<PytestTestKind>,
    reading: CollectionReading,
) -> Option<PytestTest<'db>> {
    let symbol = binding.place(db).as_symbol()?;
    let table = place_table(db, binding.scope(db));
    let name = table.symbol(symbol).name();
    let assigned_flag = assigned_test_flag(db, binding.scope(db), name);
    // a function imported under another name may be flagged where it is defined
    if !may_name_test(db, binding.program_file(db), name)
        && assigned_flag != Some(TestFlag::Collected)
        && !matches!(binding.kind(db), DefinitionKind::ImportFrom(_))
    {
        return None;
    }

    let scope = enclosing_scope(db, binding)?;
    let (kind, enclosing_class) = match scope {
        EnclosingScope::Module => (PytestTestKind::Pytest, None),
        EnclosingScope::Class(class) => (class_kind(class)?, Some(class)),
    };
    // unittest's loader names the test methods of a `unittest.TestCase` by their `test` prefix
    if kind == PytestTestKind::StdlibUnittest && !(name.starts_with("test") || name == "runTest") {
        return None;
    }
    if name == "runTest"
        && (kind != PytestTestKind::StdlibUnittest
            || has_unittest_test_methods(db, original_class_type(db, enclosing_class?)?))
    {
        return None;
    }
    if !reading.is_available(db, binding) {
        return None;
    }

    let function = if matches!(binding.kind(db), DefinitionKind::Function(_))
        && is_excluded_test_function(db, binding)
    {
        return None;
    } else if matches!(binding.kind(db), DefinitionKind::Function(_)) {
        binding
    } else {
        let function = match binding_value_type(db, binding) {
            Type::FunctionLiteral(function) => function,
            Type::BoundMethod(method) => method.function(db)?,
            _ => return None,
        };
        test_function_definition(db, function)
    };

    if super::fixtures::fixture_declaration(db, function).is_some() {
        return None;
    }

    // pytest names the tests of its own classes by `python_functions`, unless their `__test__`
    // says otherwise
    if kind == PytestTestKind::Pytest {
        let flag = assigned_flag.unwrap_or_else(|| defined_test_flag(db, function));
        let collected = match flag {
            TestFlag::Collected => true,
            TestFlag::LeftOut => false,
            TestFlag::ByName => {
                collection_conventions(db, binding.program_file(db)).collects_function_name(name)
            }
        };
        if !collected {
            return None;
        }
    }

    Some(PytestTest {
        binding,
        function,
        kind,
        enclosing_class,
    })
}

/// Returns whether a property decorator excludes a function from collection.
pub(super) fn is_excluded_test_function<'db>(db: &'db dyn Db, definition: Definition<'db>) -> bool {
    let DefinitionKind::Function(function) = definition.kind(db) else {
        return false;
    };

    let module = parsed_module(db, definition.python_file(db)).load(db);
    let decorators = &function.node(&module).decorator_list;
    if decorators.is_empty() {
        return false;
    }

    let inference = function_known_decorators(db, definition);
    for decorator in decorators {
        match inference.expression_type(&decorator.expression) {
            Some(Type::ClassLiteral(class)) if class.is_known(db, KnownClass::Property) => {
                return true;
            }
            Some(Type::ClassLiteral(class))
                if class.is_known(db, KnownClass::Staticmethod)
                    || class.is_known(db, KnownClass::Classmethod) => {}
            // Unknown outer decorators can transform the value. Only inspect beneath the
            // method wrappers that pytest itself unwraps during collection.
            _ => return false,
        }
    }

    false
}

/// Returns the assigned target's type before assignment error recovery.
///
/// For `class Test: __test__ = False`, class-member lookup exposes `bool`, but reading the
/// assignment target preserves `Literal[False]`, allowing collection to recognize the opt-out.
///
/// An inherited `__test__` binding may belong to another file. Tracking keeps that file's AST and
/// semantic-index dependencies on the defining binding, so subclasses share the result and
/// unrelated edits to the defining file need not invalidate their collection queries.
#[salsa::tracked(returns(copy))]
fn binding_value_type<'db>(db: &'db dyn Db, binding: Definition<'db>) -> Type<'db> {
    let _home = super::project::HomeComputation::enter("pytest::collection::binding_value_type");
    let module = parsed_module(db, binding.python_file(db)).load(db);
    let target = match binding.kind(db) {
        DefinitionKind::Assignment(assignment) => Some(assignment.target(&module)),
        DefinitionKind::AnnotatedAssignment(assignment) if assignment.has_value() => {
            Some(assignment.target(&module))
        }
        _ => None,
    };
    target.map_or_else(
        || binding_type(db, binding),
        |target| definition_expression_type(db, binding, target),
    )
}

/// Uses surviving bindings' assigned values when lookup returns a declared or widened type.
fn place_value_type<'db>(db: &'db dyn Db, place: Place<'db>) -> Option<Type<'db>> {
    let Place::Defined(place) = place else {
        return None;
    };
    let Some(definition) = place.provenance.definition() else {
        return Some(place.ty);
    };
    let resolution = DefinitionResolution::from_bindings(
        db,
        use_def_map(db, definition.scope(db)).end_of_scope_bindings(definition.place(db)),
    );
    match resolution.definitions() {
        [] => None,
        [binding] => Some(binding_value_type(db, *binding)),
        _ => Some(place.ty),
    }
}

/// Returns the definition of a function that may be imported from another file.
///
/// This is tracked because `FunctionType::definition` reads the function's semantic index.
/// Without this boundary, unrelated edits to that file could make importing bindings' collection
/// queries rerun. Tracking lets Salsa stop that invalidation when the returned definition is unchanged.
#[salsa::tracked(returns(copy))]
fn test_function_definition<'db>(db: &'db dyn Db, function: FunctionType<'db>) -> Definition<'db> {
    let _home =
        super::project::HomeComputation::enter("pytest::collection::test_function_definition");
    function.definition(db)
}

#[derive(Debug, Clone, Copy)]
enum EnclosingScope<'db> {
    Module,
    Class(Definition<'db>),
}

fn enclosing_scope<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
) -> Option<EnclosingScope<'db>> {
    let file = definition.program_file(db);
    let index = semantic_index(db, file);
    let scope = definition.file_scope(db);

    match index.scope(scope).kind() {
        ScopeKind::Module => Some(EnclosingScope::Module),
        ScopeKind::Class => {
            let class_ref = index.scope(scope).node().as_class()?;
            Some(EnclosingScope::Class(
                index.expect_single_definition(db, class_ref),
            ))
        }
        _ => None,
    }
}

/// Returns the collection kind for a class under its file's collection conventions.
///
/// Returns [`PytestTestKind::Pytest`] for classes named as `python_classes` says and whose
/// constructors are inherited from `object`, or [`PytestTestKind::StdlibUnittest`] for
/// `unittest.TestCase` subclasses. In either case, the class must be at module scope or nested in an
/// eligible class that does not inherit from `unittest.TestCase`. Abstract classes and classes
/// with a falsy `__test__` flag (including an inherited flag) are excluded.
///
/// Returns `None` when `definition` is not a class, the class fails those collection rules, or
/// its type or constructors cannot be resolved. This does not check the module's filename or
/// whether the class contains any test methods.
fn pytest_test_class_kind<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    reading: CollectionReading,
) -> Option<PytestTestKind> {
    let DefinitionKind::Class(class_ref) = definition.kind(db) else {
        return None;
    };
    if !reading.is_available(db, definition) {
        return None;
    }

    match enclosing_scope(db, definition)? {
        EnclosingScope::Module => {}
        EnclosingScope::Class(parent) => {
            if pytest_test_class_kind(db, parent, reading) != Some(PytestTestKind::Pytest) {
                return None;
            }
        }
    }

    let module = parsed_module(db, definition.python_file(db)).load(db);
    class_collection_kind(
        db,
        definition,
        class_ref.node(&module).name.as_str(),
        reading,
    )
}

/// Returns how pytest collects the tests of the class `definition` defines when it finds the class
/// bound to `name`, wherever it finds it: [`PytestTestKind::Pytest`] for a class named as
/// `python_classes` says (see [`CollectionConventions`]) that
/// inherits both constructors from `object`, [`PytestTestKind::StdlibUnittest`] for a
/// `unittest.TestCase` subclass, and `None` for an abstract class, one with a falsy `__test__` or
/// one whose type is not known. whether it is abstract is read as `reading` reads it
pub(super) fn class_collection_kind<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    name: &str,
    reading: CollectionReading,
) -> Option<PytestTestKind> {
    let named = collection_conventions(db, definition.program_file(db)).collects_class_name(name);
    class_collection_kind_named(db, definition, named, reading)
}

/// [`class_collection_kind`] where `named` says whether `python_classes` names the class by the
/// name it is found under, as a name a hook may add to it does (see [`NamingWidening`])
pub(super) fn class_collection_kind_named<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    named: bool,
    reading: CollectionReading,
) -> Option<PytestTestKind> {
    let class = original_class_type(db, definition)?;
    let env = ProgramEnvironment::from_file(definition.program_file(db));
    let test_flag = class
        .class_member(db, &env, "__test__", MemberLookupPolicy::default())
        .place;
    if place_value_type(db, test_flag).is_some_and(|flag| flag.bool(db, &env).is_always_false()) {
        return None;
    }

    if reading.leaves_out(class_abstractness(db, class)) {
        return None;
    }

    if is_unittest_test_case(db, class) {
        return Some(PytestTestKind::StdlibUnittest);
    }

    // a class whose `__test__` is `True` itself is collected whatever its name
    // (`PyCollector.istestclass`)
    if !named && place_value_type(db, test_flag).and_then(Type::as_bool_literal) != Some(true) {
        return None;
    }

    has_default_pytest_constructors(db, class).then_some(PytestTestKind::Pytest)
}

/// whether the `def` `definition` is a test at home because its class declares a fixture, where
/// pytest does not collect the class itself: a method pytest would collect by its name, as a test
/// of a class it collects is (see [`test_for_binding`]), of a class whose MRO declares a fixture
/// (see [`declares_fixture`])
///
/// ```py
/// class Base:                  # not collected: its name doesn't match `python_classes`
///     @pytest.fixture
///     def db(self) -> Database: ...
///
///     def test_shared(self, db): ...   # a test at home, `db` is `Database`
/// ```
///
/// declaring a fixture is evidence the class is test code, which a subclass pytest collects
/// inherits the method from with the fixture or an override of it
pub(super) fn declared_fixture_test<'db>(db: &'db dyn Db, definition: Definition<'db>) -> bool {
    if !matches!(definition.kind(db), DefinitionKind::Function(_)) {
        return false;
    }
    let Some(EnclosingScope::Class(class)) = enclosing_scope(db, definition) else {
        return false;
    };
    let Some(symbol) = definition.place(db).as_symbol() else {
        return false;
    };
    let name = place_table(db, definition.scope(db)).symbol(symbol).name();
    let collected = match assigned_test_flag(db, definition.scope(db), name)
        .unwrap_or_else(|| defined_test_flag(db, definition))
    {
        TestFlag::Collected => true,
        TestFlag::LeftOut => false,
        TestFlag::ByName => {
            collection_conventions(db, definition.program_file(db)).collects_function_name(name)
        }
    };
    collected
        && CollectionReading::Home.is_available(db, definition)
        && !is_excluded_test_function(db, definition)
        && super::fixtures::fixture_declaration(db, definition).is_none()
        && original_class_type(db, class)
            .is_some_and(|class| !is_unittest_test_case(db, class) && declares_fixture(db, class))
}

/// whether the MRO of `class` declares a fixture: a fixture pytest's `dir()` and `getattr` find on
/// the class, the binding of a name in the first class of the MRO that binds it, read off its
/// decorator or the `pytest.fixture(...)` call it is assigned (see
/// [`super::fixtures::fixture_declaration`]). a binding that is neither is not read through its
/// type, which would apply decorators to the class's other methods
#[salsa::tracked(returns(copy), cycle_initial = |_, _, _, _| false)]
fn declares_fixture<'db>(db: &'db dyn Db, class: ClassLiteral<'db>) -> bool {
    let _home = super::project::HomeComputation::enter("pytest::collection::declares_fixture");
    let mut classes = Vec::new();
    for base in class.iter_mro(db) {
        match base {
            ClassBase::Class(base) => match base.static_class_literal(db) {
                Some(base) => classes.push(base),
                // the namespace of a class made at runtime is not read
                None => return false,
            },
            ClassBase::Protocol | ClassBase::Generic | ClassBase::TypedDict(_) => {}
            ClassBase::Any | ClassBase::Dynamic(_) | ClassBase::Divergent(_) => return false,
        }
    }
    let mut seen: FxHashSet<&Name> = FxHashSet::default();
    for base in &classes {
        let scope = base.body_scope(db);
        for symbol in place_table(db, scope).symbols() {
            let name = symbol.name();
            if seen.contains(name) {
                continue;
            }
            let Some((definitions, _)) = end_of_scope_runtime_definitions(db, scope, name) else {
                continue;
            };
            if definitions.is_empty() {
                continue;
            }
            seen.insert(name);
            if definitions
                .iter()
                .any(|definition| super::fixtures::fixture_declaration(db, *definition).is_some())
            {
                return true;
            }
        }
    }
    false
}

/// Returns whether `definition` is a class whose methods unittest's loader collects: a
/// `unittest.TestCase` subclass at module scope that can be instantiated.
fn is_unittest_test_class<'db>(db: &'db dyn Db, definition: Definition<'db>) -> bool {
    matches!(definition.kind(db), DefinitionKind::Class(_))
        && super::is_available_definition(db, definition)
        && matches!(
            enclosing_scope(db, definition),
            Some(EnclosingScope::Module)
        )
        && original_class_type(db, definition).is_some_and(|class| {
            is_unittest_test_case(db, class)
                && !CollectionReading::Check.leaves_out(class_abstractness(db, class))
        })
}

/// Returns whether `class` inherits both constructors from `object`.
fn has_default_pytest_constructors(db: &dyn Db, class: ClassLiteral<'_>) -> bool {
    let Some(class) = class.as_static() else {
        return false;
    };
    let env = ProgramEnvironment::from_file(class.program_file(db));
    let Some(object) = KnownClass::Object.try_to_class_literal(db, &env) else {
        return false;
    };

    ["__init__", "__new__"].into_iter().all(|name| {
        let actual = ClassLiteral::Static(class)
            .class_member(db, &env, name, MemberLookupPolicy::default())
            .place;
        let expected = ClassLiteral::Static(object)
            .class_member(db, &env, name, MemberLookupPolicy::default())
            .place;
        let (Place::Defined(actual), Place::Defined(expected)) = (actual, expected) else {
            return false;
        };

        actual.provenance == expected.provenance
    })
}

/// Returns whether the class inherits from the canonical `unittest.TestCase`.
fn is_unittest_test_case(db: &dyn Db, class: ClassLiteral<'_>) -> bool {
    class
        .iter_mro(db)
        .filter_map(ClassBase::into_class)
        .any(|ancestor| ancestor.is_known(db, KnownClass::UnittestTestCase))
}

/// Unittest uses `runTest` only when no named test methods are available, including inherited ones.
fn has_unittest_test_methods<'db>(db: &'db dyn Db, class: ClassLiteral<'db>) -> bool {
    let env = ProgramEnvironment::from_file(class.program_file(db));
    class
        .iter_mro(db)
        .filter_map(ClassBase::into_class)
        .filter_map(|ancestor| ancestor.static_class_literal(db))
        .any(|ancestor| {
            place_table(db, ancestor.body_scope(db))
                .symbols()
                .any(|symbol| {
                    if !symbol.name().starts_with("test") {
                        return false;
                    }
                    let member = class
                        .class_member(db, &env, symbol.name(), MemberLookupPolicy::default())
                        .place;
                    place_value_type(db, member)
                        .is_some_and(|ty| ty.try_upcast_to_callable(db, &env).is_some())
                })
        })
}

/// Returns whether pytest collects tests from `file`: whether every configuration pytest may use
/// for it names it as a test module (see [`CollectionConventions`]), and it does not set a falsy
/// `__test__`.
pub(super) fn is_pytest_test_file(db: &dyn Db, file: ProgramFile<'_>) -> bool {
    collection_conventions(db, file).collects_file(db, file) && !sets_falsy_test_flag(db, file)
}

/// whether the module `file` sets a falsy `__test__`, which has pytest collect nothing from it
pub(super) fn sets_falsy_test_flag(db: &dyn Db, file: ProgramFile<'_>) -> bool {
    let env = ProgramEnvironment::from_file(file);
    place_value_type(
        db,
        symbol(
            db,
            global_scope(db, file),
            "__test__",
            ConsideredDefinitions::EndOfScope,
        )
        .place,
    )
    .is_some_and(|flag| flag.bool(db, &env).is_always_false())
}

/// What the `__test__` attribute pytest reads from a function says about collecting it
/// (`PyCollector.istestfunction` and `pytest_pycollect_makeitem`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TestFlag {
    /// `True` itself: pytest collects the function whatever its name.
    Collected,
    /// A falsy value: pytest leaves the function out.
    LeftOut,
    /// A value whose truthiness is not known, which may leave the function out or not; its name
    /// decides.
    ByName,
}

/// The `__test__` flag the module or class whose scope is `scope` gives the function it binds to
/// `name`, as the scope last assigns it (`name.__test__ = False`), or `None` when the scope assigns
/// none.
///
/// A flag a decorator, another scope or `setattr` gives the function is not read.
pub(super) fn assigned_test_flag<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
    name: &str,
) -> Option<TestFlag> {
    let table = place_table(db, scope);
    let attribute = format!("{name}.__test__");
    let place = table
        .members_of_symbol(name)
        .find(|place| table.place(*place).to_string() == attribute)?;
    let use_def = use_def_map(db, scope);
    let resolution = DefinitionResolution::from_bindings(db, use_def.end_of_scope_bindings(place));
    let [definition] = resolution.definitions() else {
        return (!resolution.definitions().is_empty()).then_some(TestFlag::ByName);
    };
    if !binds_one_value(db, use_def.end_of_scope_bindings(place)) {
        return Some(TestFlag::ByName);
    }
    let DefinitionKind::Assignment(assignment) = definition.kind(db) else {
        return Some(TestFlag::ByName);
    };
    let module = parsed_module(db, definition.python_file(db)).load(db);
    let env = ProgramEnvironment::from_file(definition.program_file(db));
    Some(
        match definition_expression_type(db, *definition, assignment.value(&module)) {
            value if value.as_bool_literal() == Some(true) => TestFlag::Collected,
            value if value.bool(db, &env).is_always_false() => TestFlag::LeftOut,
            _ => TestFlag::ByName,
        },
    )
}

/// The `__test__` flag the scope that defines `function` gives it under its own name (see
/// [`assigned_test_flag`]).
pub(super) fn defined_test_flag<'db>(db: &'db dyn Db, function: Definition<'db>) -> TestFlag {
    function
        .place(db)
        .as_symbol()
        .and_then(|symbol| {
            let name = place_table(db, function.scope(db)).symbol(symbol).name();
            assigned_test_flag(db, function.scope(db), name)
        })
        .unwrap_or(TestFlag::ByName)
}

/// Returns whether `name` may name a test of `file`, pytest's or unittest's.
fn may_name_test(db: &dyn Db, file: ProgramFile<'_>, name: &str) -> bool {
    name.starts_with("test")
        || name == "runTest"
        || collection_conventions(db, file).collects_function_name(name)
}

/// pytest's default `python_files`
const DEFAULT_PYTHON_FILES: [&str; 2] = ["test_*.py", "*_test.py"];
/// pytest's default `python_classes`
const DEFAULT_PYTHON_CLASSES: [&str; 1] = ["Test"];
/// pytest's default `python_functions`
const DEFAULT_PYTHON_FUNCTIONS: [&str; 1] = ["test"];

/// The names pytest collects tests by in a file, under each configuration it may use for the file
/// (see [`pytest_configurations`]): its `python_files`, `python_classes` and `python_functions`
/// options, or their defaults.
///
/// A file, class or function is collected only when every one of those configurations names it so:
/// which configuration a run uses is the invocation's choice, and a function only some of them
/// collect may never be run as a test.
#[derive(Debug, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct CollectionConventions {
    /// The naming of each configuration.
    namings: Box<[Naming]>,
}

/// The names one configuration collects tests by, each `None` when it is not known.
#[derive(Debug, Clone, Eq, PartialEq, get_size2::GetSize)]
struct Naming {
    files: Option<Box<[Box<str>]>>,
    classes: Option<Box<[Box<str>]>>,
    functions: Option<Box<[Box<str>]>>,
}

impl Naming {
    fn of(options: Option<&ConfiguredOptions>) -> Self {
        let list = |option: Option<&ListOption>, default: &[&str]| -> Option<Box<[Box<str>]>> {
            let values = match option {
                Some(option) => option.values(default)?,
                None => default.to_vec(),
            };
            Some(values.into_iter().map(Box::from).collect())
        };
        Self {
            files: list(
                options.map(|options| &options.python_files),
                &DEFAULT_PYTHON_FILES,
            ),
            classes: list(
                options.map(|options| &options.python_classes),
                &DEFAULT_PYTHON_CLASSES,
            ),
            functions: list(
                options.map(|options| &options.python_functions),
                &DEFAULT_PYTHON_FUNCTIONS,
            ),
        }
    }
}

impl CollectionConventions {
    /// Returns whether pytest collects tests from `file`.
    ///
    /// pytest takes a `.py` file whose path matches one of the `python_files` patterns, as
    /// `_pytest.pathlib.fnmatch_ex` matches it: a pattern with no `/` against the file's name, any
    /// other against its whole path. A `.by` module transpiles to the `.py` of the same stem, which
    /// is the file pytest collects.
    pub(super) fn collects_file(&self, db: &dyn Db, file: ProgramFile<'_>) -> bool {
        let Some(path) = collected_path(db, file) else {
            return false;
        };
        self.all(|naming| {
            naming
                .files
                .iter()
                .flatten()
                .any(|pattern| path_matches_file_pattern(&path, pattern))
        })
    }

    /// Returns whether pytest collects a class bound to `name` as a test class, unless it is a
    /// `unittest.TestCase`, which pytest collects by any name.
    pub(super) fn collects_class_name(&self, name: &str) -> bool {
        self.all(|naming| {
            naming
                .classes
                .as_ref()
                .is_some_and(|classes| matches_prefix_or_glob(classes, name))
        })
    }

    /// Returns whether pytest collects a function bound to `name` as a test, unless it is a method
    /// of a `unittest.TestCase`, which unittest's loader names.
    pub(super) fn collects_function_name(&self, name: &str) -> bool {
        self.all(|naming| {
            naming
                .functions
                .as_ref()
                .is_some_and(|functions| matches_prefix_or_glob(functions, name))
        })
    }

    /// Returns whether one of the configurations collects a function bound to `name` by its name,
    /// which [`Self::collects_function_name`] requires of all of them.
    pub(super) fn may_collect_function_name(&self, name: &str) -> bool {
        self.namings.iter().any(|naming| {
            naming
                .functions
                .as_ref()
                .is_some_and(|functions| matches_prefix_or_glob(functions, name))
        })
    }

    /// Returns whether one of the configurations collects a class bound to `name` by its name,
    /// which [`Self::collects_class_name`] requires of all of them.
    pub(super) fn may_collect_class_name(&self, name: &str) -> bool {
        self.namings.iter().any(|naming| {
            naming
                .classes
                .as_ref()
                .is_some_and(|classes| matches_prefix_or_glob(classes, name))
        })
    }

    fn all(&self, matches: impl Fn(&Naming) -> bool) -> bool {
        self.namings.iter().all(matches)
    }
}

/// Returns the conventions of every one of `files`, each naming once: what one of them may collect
/// by name, one configuration of the result may (see
/// [`CollectionConventions::may_collect_function_name`]).
pub(super) fn merged_conventions<'db>(
    db: &'db dyn Db,
    files: impl IntoIterator<Item = ProgramFile<'db>>,
) -> CollectionConventions {
    let mut namings: Vec<Naming> = Vec::new();
    for file in files {
        for naming in &collection_conventions(db, file).namings {
            if !namings.contains(naming) {
                namings.push(naming.clone());
            }
        }
    }
    CollectionConventions {
        namings: namings.into_boxed_slice(),
    }
}

/// the path pytest matches `python_files` against for `file`: its own for a `.py` file, and the
/// `.py` it transpiles to for a `.by` module. `None` for any other file
fn collected_path(db: &dyn Db, file: ProgramFile<'_>) -> Option<SystemPathBuf> {
    let path = file.file(db).path(db).as_system_path()?;
    match path.extension() {
        Some("py") => Some(path.to_path_buf()),
        Some("by") => Some(path.with_extension("py")),
        _ => None,
    }
}

/// whether `path` matches the `python_files` pattern `pattern`, as `_pytest.pathlib.fnmatch_ex`
/// matches it: a pattern with no `/` against the file's name, any other against its whole path
fn path_matches_file_pattern(path: &SystemPath, pattern: &str) -> bool {
    if pattern.contains('/') {
        if path.is_absolute() && !pattern.starts_with('/') {
            fnmatch(path.as_str(), &format!("*/{pattern}"))
        } else {
            fnmatch(path.as_str(), pattern)
        }
    } else {
        path.file_name().is_some_and(|name| fnmatch(name, pattern))
    }
}

/// the patterns a hook of the session may add to one of pytest's naming options once the
/// configuration file is read, as `config.addinivalue_line("python_functions", "check_")` adds
/// `check_` (see [`NamingWidening`])
#[derive(Debug, Clone, Default, Eq, PartialEq, Hash, get_size2::GetSize)]
pub(super) struct AddedNames {
    /// the patterns written, each as pytest matches an entry of the option
    patterns: Box<[Box<str>]>,
}

impl AddedNames {
    /// records `pattern`, a line written to the option
    pub(super) fn add(&mut self, pattern: &str) {
        if !self.patterns.iter().any(|added| &**added == pattern) {
            let mut patterns = std::mem::take(&mut self.patterns).into_vec();
            patterns.push(Box::from(pattern));
            self.patterns = patterns.into_boxed_slice();
        }
    }

    fn merge(&mut self, other: &Self) {
        for pattern in &other.patterns {
            self.add(pattern);
        }
    }

    /// keeps only the patterns `other` adds too
    fn intersect(&mut self, other: &Self) {
        if self
            .patterns
            .iter()
            .all(|pattern| other.patterns.contains(pattern))
        {
            return;
        }
        self.patterns = std::mem::take(&mut self.patterns)
            .into_iter()
            .filter(|pattern| other.patterns.contains(pattern))
            .collect();
    }

    /// whether a function or class bound to `name` may be collected by one of the patterns added
    pub(super) fn may_name(&self, name: &str) -> bool {
        matches_prefix_or_glob(&self.patterns, name)
    }

    /// whether a pattern was added
    pub(super) fn is_empty(&self) -> bool {
        self.patterns.is_empty()
    }

    /// whether `file` matches one of the `python_files` patterns added
    pub(super) fn may_name_file(&self, db: &dyn Db, file: ProgramFile<'_>) -> bool {
        !self.patterns.is_empty()
            && collected_path(db, file).is_some_and(|path| {
                self.patterns
                    .iter()
                    .any(|pattern| path_matches_file_pattern(&path, pattern))
            })
    }
}

/// one of the options pytest names tests by
#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash, get_size2::GetSize)]
pub(super) enum NamingOption {
    Files,
    Classes,
    Functions,
}

impl NamingOption {
    /// the naming option `name` is, `None` for an option that is not one
    pub(super) fn named(name: &str) -> Option<Self> {
        match name {
            "python_files" => Some(Self::Files),
            "python_classes" => Some(Self::Classes),
            "python_functions" => Some(Self::Functions),
            _ => None,
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Files => "python_files",
            Self::Classes => "python_classes",
            Self::Functions => "python_functions",
        }
    }
}

/// what a write to the naming options that is not read is (see [`UnreadNamingWrite`])
#[derive(Debug, Clone, Eq, PartialEq, Hash, get_size2::GetSize)]
pub(super) enum UnreadNaming {
    /// a call of `addinivalue_line` whose line is not read, for the option it names, or one whose
    /// option is not read, which may be a naming option
    Line(Option<NamingOption>),
    /// the list `getini` returns for a naming option, which code it is handed may add to, or for
    /// an option that is not read, which may be one
    List(Option<NamingOption>),
    /// `addinivalue_line` or `getini` read other than to call it, as `add =
    /// config.addinivalue_line` or `getattr(config, name)` does
    Method,
    /// a write of an attribute of the configuration, as `config.getini = ...` is, or of one whose
    /// name may be either method, as `setattr(config, name, ...)` is, or a use of `inicfg` that
    /// may write it, as `config.inicfg["python_files"] = ...` is
    ConfigAttribute,
    /// a binding of a hook that is not read: a value that may be a routine but whose code is not
    /// read, as a function a decorator may replace is
    Hook,
    /// a plugin class whose bases are not known, which may bind any hook
    PluginClass,
    /// a plugin registered while pytest runs that is not read
    Plugin,
    /// a function called, of a module that is not checked, that makes such a write
    Call,
    /// a call that adds a pattern, of `addinivalue_line` or of a function that does, which may not
    /// be made each time the function making it runs, as one in a branch of an `if` may not
    Conditional,
    /// a call of `addinivalue_line` on a value that may not be the configuration, as one whose
    /// type the checker cannot see into may not
    Receiver,
    /// a call of `addinivalue_line` an argument of which may be one of several literals, of which
    /// a run passes one
    OneOf,
    /// a call that adds a pattern through a function that may not be the one called: its name may
    /// be bound to another, or bound where it may not run
    Callee,
    /// a binding of the hook, the hook's name where it is known, that may not be what pytest
    /// reads: one of several, or one made where it may not run
    Binding(Option<Name>),
    /// a plugin whose hooks add a pattern registered where it may not be registered on every run
    Registration,
    /// a write made only by a hook pytest is not known to call before it collects the tests the
    /// pattern would name, the hook's name where it is known
    AfterCollection(Option<Name>),
}

/// where a hook writes to the naming options
#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct NamingSite<'db> {
    pub(super) file: ProgramFile<'db>,
    pub(super) range: TextRange,
}

/// a write to one of the naming options a hook may make that is not read, where it is written. it
/// adds no pattern (see [`NamingWidening`])
#[derive(Debug, Clone, Eq, PartialEq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct UnreadNamingWrite<'db> {
    pub(super) file: ProgramFile<'db>,
    pub(super) range: TextRange,
    pub(super) unread: UnreadNaming,
}

impl<'db> UnreadNamingWrite<'db> {
    fn site(&self) -> NamingSite<'db> {
        NamingSite {
            file: self.file,
            range: self.range,
        }
    }
}

/// the patterns hooks add to each of the naming options pytest collects tests by, which it reads
/// as it collects each module (`python_files`), class (`python_classes`) and function
/// (`python_functions`): `config.addinivalue_line` appends a line to the list pytest caches
///
/// a module, class or function only these patterns collect is not a test at home, whose types
/// are read off the configuration files alone. the check pass collects it maybe, and verifies the
/// items it may make, as it does for a class whose abstractness is undetermined
#[derive(Debug, Clone, Default, Eq, PartialEq, Hash, get_size2::GetSize)]
pub(super) struct NamingPatterns {
    pub(super) files: AddedNames,
    pub(super) classes: AddedNames,
    pub(super) functions: AddedNames,
}

impl NamingPatterns {
    /// what the naming option `option` may be given
    pub(super) fn option_mut(&mut self, option: NamingOption) -> &mut AddedNames {
        match option {
            NamingOption::Files => &mut self.files,
            NamingOption::Classes => &mut self.classes,
            NamingOption::Functions => &mut self.functions,
        }
    }

    /// adds the patterns `other` adds
    pub(super) fn merge(&mut self, other: &Self) {
        self.files.merge(&other.files);
        self.classes.merge(&other.classes);
        self.functions.merge(&other.functions);
    }

    /// adds the patterns `other` adds to the options pytest reads once a module is imported,
    /// `python_classes` and `python_functions`
    pub(super) fn merge_after_import(&mut self, other: &Self) {
        self.classes.merge(&other.classes);
        self.functions.merge(&other.functions);
    }

    /// keeps only the patterns `other` adds too
    pub(super) fn intersect(&mut self, other: &Self) {
        self.files.intersect(&other.files);
        self.classes.intersect(&other.classes);
        self.functions.intersect(&other.functions);
    }
}

/// what hooks may add to the naming options pytest collects tests by (see [`NamingPatterns`]),
/// and where they write to them
///
/// a write that is not read adds no pattern, and what it may name is not collected: it is reported
/// where it is written instead. so is a write made only by a hook pytest is not known to call
/// before it collects the tests the pattern would name
#[derive(Debug, Clone, Default, Eq, PartialEq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct NamingWidening<'db> {
    pub(super) patterns: NamingPatterns,
    /// where the patterns that are read are written, each once
    written: Box<[NamingSite<'db>]>,
    /// the writes that are not read, each once, in the order they are found
    pub(super) unread: Box<[UnreadNamingWrite<'db>]>,
    /// the writes hooks pytest is not known to call before it collects make, each once, which
    /// are not read where a hook of the same plugin it is known to call makes them too (see
    /// [`Self::finish`])
    after_collection: Box<[UnreadNamingWrite<'db>]>,
}

impl<'db> NamingWidening<'db> {
    /// records that a pattern that is read is written at `site`
    pub(super) fn record_written(&mut self, site: NamingSite<'db>) {
        if !self.written.contains(&site) {
            let mut written = std::mem::take(&mut self.written).into_vec();
            written.push(site);
            self.written = written.into_boxed_slice();
        }
    }

    /// records a write that is not read
    pub(super) fn record_unread(&mut self, write: UnreadNamingWrite<'db>) {
        // a site is reported once, whatever it is taken for
        if !self
            .unread
            .iter()
            .any(|unread| unread.site() == write.site())
        {
            let mut unread = std::mem::take(&mut self.unread).into_vec();
            unread.push(write);
            self.unread = unread.into_boxed_slice();
        }
    }

    fn record_after_collection(&mut self, write: UnreadNamingWrite<'db>) {
        if !self
            .after_collection
            .iter()
            .any(|late| late.site() == write.site())
        {
            let mut late = std::mem::take(&mut self.after_collection).into_vec();
            late.push(write);
            self.after_collection = late.into_boxed_slice();
        }
    }

    /// where the patterns that are read are written
    pub(super) fn written_sites(&self) -> impl Iterator<Item = NamingSite<'db>> + '_ {
        self.written.iter().copied()
    }

    /// adds the patterns `other` adds, the sites it writes them at and the writes it does not read
    pub(super) fn merge(&mut self, other: &Self) {
        self.patterns.merge(&other.patterns);
        for site in &other.written {
            self.record_written(*site);
        }
        for write in &other.unread {
            self.record_unread(write.clone());
        }
        for write in &other.after_collection {
            self.record_after_collection(write.clone());
        }
    }

    /// adds the writes `other` does not read, and the write `write` in place of the patterns
    /// `other` adds, where it adds any, which are not read
    pub(super) fn merge_unread(&mut self, other: &Self, write: UnreadNamingWrite<'db>) {
        if other.written_sites().next().is_some() {
            self.record_unread(write);
        }
        for unread in &other.unread {
            self.record_unread(unread.clone());
        }
        for write in &other.after_collection {
            self.record_after_collection(write.clone());
        }
    }

    /// records every write `other` makes that may add a pattern as one made by the hook `hook`,
    /// which pytest is not known to call before it collects, so that it adds nothing
    pub(super) fn merge_after_collection(&mut self, other: &Self, hook: Option<&Name>) {
        // what may only change how the options are read adds no pattern either way
        let adds = other
            .unread
            .iter()
            .filter(|write| {
                !matches!(
                    write.unread,
                    UnreadNaming::List(_) | UnreadNaming::Method | UnreadNaming::ConfigAttribute
                )
            })
            .map(UnreadNamingWrite::site);
        for site in other.written_sites().chain(adds) {
            self.record_after_collection(UnreadNamingWrite {
                file: site.file,
                range: site.range,
                unread: UnreadNaming::AfterCollection(hook.cloned()),
            });
        }
        for write in &other.after_collection {
            self.record_after_collection(write.clone());
        }
    }

    /// settles the writes of one plugin's hooks, once they are all merged in: reports, as not
    /// read, each write only hooks pytest is not known to call before it collects make, as one a
    /// hook it is known to call makes too adds its pattern, and drops a call of `addinivalue_line`
    /// on what may not be the configuration that is read where a caller passes the configuration,
    /// which adds the pattern there. the plugin's hooks run together, so the write that is read
    /// adds what the other would whenever it runs, which another plugin's write to the same site
    /// does not: it adds its pattern only where that plugin is registered
    pub(super) fn finish(&mut self) {
        let unread = std::mem::take(&mut self.unread);
        self.unread = unread
            .into_vec()
            .into_iter()
            .filter(|write| {
                write.unread != UnreadNaming::Receiver || !self.written.contains(&write.site())
            })
            .collect();
        for write in std::mem::take(&mut self.after_collection) {
            if !self.written.contains(&write.site()) {
                self.record_unread(write);
            }
        }
    }
}

/// Returns the [`CollectionConventions`] of `file`.
pub(super) fn collection_conventions<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
) -> &'db CollectionConventions {
    let directory = file
        .file(db)
        .path(db)
        .as_system_path()
        .and_then(SystemPath::parent)
        .map(SystemPath::to_path_buf);
    directory_conventions(db, file.program(db), directory)
}

/// Returns the [`CollectionConventions`] of the files in `directory`, or of a file with no
/// directory, such as an unsaved one, which no configuration file configures.
#[allow(
    clippy::needless_pass_by_value,
    reason = "Salsa requires owned query keys, and lint expectations cannot observe diagnostics from the generated function"
)]
#[salsa::tracked(returns(ref), heap_size = ruff_memory_usage::heap_size)]
fn directory_conventions<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
    directory: Option<SystemPathBuf>,
) -> CollectionConventions {
    let _home = super::project::HomeComputation::enter("pytest::collection::directory_conventions");
    let configurations = match &directory {
        Some(directory) => {
            pytest_configurations(db, directory, project_root(db, program, directory))
        }
        None => vec![PytestConfiguration::default()],
    };
    let mut namings: Vec<Naming> = Vec::new();
    for configuration in configurations {
        let naming = Naming::of(configuration.options);
        if !namings.contains(&naming) {
            namings.push(naming);
        }
    }
    CollectionConventions {
        namings: namings.into_boxed_slice(),
    }
}

/// Returns whether `name` starts with one of `options` or matches one of those that are glob
/// patterns, as `PyCollector._matches_prefix_or_glob_option` does.
fn matches_prefix_or_glob(options: &[Box<str>], name: &str) -> bool {
    options.iter().any(|option| {
        name.starts_with(&**option) || (option.contains(['*', '?', '[']) && fnmatch(name, option))
    })
}

/// Returns whether `name` matches the shell-style `pattern`, as python's `fnmatch.fnmatchcase`
/// matches it: `*` matches any text, `/` included, `?` any one character, `[seq]` any character in
/// `seq` and `[!seq]` any character not in it.
pub(super) fn fnmatch(name: &str, pattern: &str) -> bool {
    enum Token {
        Any,
        One,
        Set {
            negated: bool,
            ranges: Vec<(char, char)>,
        },
        Literal(char),
    }

    let pattern: Vec<char> = pattern.chars().collect();
    let mut tokens = Vec::new();
    let mut index = 0;
    while let Some(&c) = pattern.get(index) {
        index += 1;
        match c {
            '*' => {
                if !matches!(tokens.last(), Some(Token::Any)) {
                    tokens.push(Token::Any);
                }
            }
            '?' => tokens.push(Token::One),
            '[' => {
                // the set ends at the first `]` after its first character, which may be `]`
                let mut end = index;
                if pattern.get(end) == Some(&'!') {
                    end += 1;
                }
                if pattern.get(end) == Some(&']') {
                    end += 1;
                }
                while pattern.get(end).is_some_and(|&c| c != ']') {
                    end += 1;
                }
                if end >= pattern.len() {
                    // an unclosed `[` is itself
                    tokens.push(Token::Literal('['));
                    continue;
                }
                let mut members = &pattern[index..end];
                index = end + 1;
                let negated = members.first() == Some(&'!');
                if negated {
                    members = &members[1..];
                }
                let mut ranges = Vec::new();
                let mut position = 0;
                while let Some(&low) = members.get(position) {
                    if members.get(position + 1) == Some(&'-')
                        && let Some(&high) = members.get(position + 2)
                    {
                        // a range whose ends are reversed holds nothing
                        if low <= high {
                            ranges.push((low, high));
                        }
                        position += 3;
                    } else {
                        ranges.push((low, low));
                        position += 1;
                    }
                }
                tokens.push(Token::Set { negated, ranges });
            }
            c => tokens.push(Token::Literal(c)),
        }
    }

    // the classic backtracking match, which only ever returns to the latest `*`
    let name: Vec<char> = name.chars().collect();
    let matches_one = |token: &Token, c: char| match token {
        Token::Any => false,
        Token::One => true,
        Token::Set { negated, ranges } => {
            ranges.iter().any(|(low, high)| (*low..=*high).contains(&c)) != *negated
        }
        Token::Literal(literal) => *literal == c,
    };
    let (mut token, mut character) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while character < name.len() {
        match tokens.get(token) {
            Some(Token::Any) => {
                star = Some((token, character));
                token += 1;
            }
            Some(current) if matches_one(current, name[character]) => {
                token += 1;
                character += 1;
            }
            _ => {
                let Some((star_token, star_character)) = star else {
                    return false;
                };
                token = star_token + 1;
                character = star_character + 1;
                star = Some((star_token, star_character + 1));
            }
        }
    }
    tokens[token..]
        .iter()
        .all(|token| matches!(token, Token::Any))
}

#[cfg(test)]
mod tests {
    use insta::assert_snapshot;
    use ruff_db::diagnostic::render::{FullRenderer, Renderer};
    use ruff_db::diagnostic::{
        Annotation, Diagnostic, DiagnosticId, DisplayDiagnosticConfig, ProgramIdentity, Severity,
    };
    use ruff_db::files::{FileRange, system_path_to_file};
    use ruff_db::parsed::parsed_module;
    use ruff_python_ast as ast;
    use ruff_text_size::Ranged;
    use ty_python_core::ProgramFile;
    use ty_python_core::definition::{Definition, DefinitionKind};
    use ty_python_core::semantic_index;

    use super::{PytestTestKind, pytest_test_for_binding, pytest_tests_in_file};
    use crate::Db;
    use crate::db::tests::{TestDb, TestDbBuilder};

    #[test]
    fn collects_pytest_and_unittest_functions() {
        let test = CollectionTest::new(
            "/src/test_example.py",
            r#"
import unittest

import pytest

def test_module(): ...
async def test_async(): ...
def helper(): ...

class TestClass:
    def test_method(self): ...

    class TestNested:
        def test_nested(self): ...

class Example:
    def test_not_collected(self): ...

class UnitCase(unittest.TestCase):
    def test_unit(self): ...

def outer():
    def test_local(): ...

@pytest.fixture
def test_fixture(): ...
"#,
        );

        assert_snapshot!(test.collected_tests(), @"
        info[pytest-collection]: Collected pytest test
         --> src/test_example.py:6:5
          |
        6 | def test_module(): ...
          |     ^^^^^^^^^^^

        info[pytest-collection]: Collected pytest test
         --> src/test_example.py:7:11
          |
        7 | async def test_async(): ...
          |           ^^^^^^^^^^

        info[pytest-collection]: Collected pytest test
          --> src/test_example.py:11:9
           |
        11 |     def test_method(self): ...
           |         ^^^^^^^^^^^

        info[pytest-collection]: Collected pytest test
          --> src/test_example.py:14:13
           |
        14 |         def test_nested(self): ...
           |             ^^^^^^^^^^^

        info[pytest-collection]: Collected unittest test
          --> src/test_example.py:20:9
           |
        20 |     def test_unit(self): ...
           |         ^^^^^^^^^
        ");
        assert!(
            pytest_test_for_binding(&test.db, test.function("test_module"))
                .expect("module test should be collected")
                .enclosing_class
                .is_none()
        );
        assert!(
            pytest_test_for_binding(&test.db, test.function("TestClass.test_method"))
                .expect("method should be collected")
                .enclosing_class
                .is_some()
        );
    }

    #[test]
    fn enclosing_classes_follow_binding_scope() {
        let test = CollectionTest::new(
            "/src/test_example.py",
            r#"
def test_module(): ...

class TestOuter[T]:
    def test_method(self): ...

    class TestInner[U]:
        def test_nested(self): ...

class Helper:
    @staticmethod
    def check(): ...

test_alias = Helper.check
"#,
        );
        let module =
            parsed_module(&test.db, test.program_file().python_file(&test.db)).load(&test.db);

        for (selector, expected) in [
            ("test_module", vec![]),
            ("TestOuter.test_method", vec!["TestOuter"]),
            (
                "TestOuter.TestInner.test_nested",
                vec!["TestInner", "TestOuter"],
            ),
        ] {
            let collected = pytest_test_for_binding(&test.db, test.function(selector))
                .expect("test should be collected");
            let classes = collected
                .enclosing_classes(&test.db, &module)
                .into_iter()
                .map(|class| class.name.as_str())
                .collect::<Vec<_>>();
            assert_eq!(classes, expected);
        }

        let helper = test.function("Helper.check");
        let alias = pytest_tests_in_file(&test.db, test.program_file())
            .iter()
            .find(|collected| collected.function == helper)
            .expect("module-level alias should be collected");
        assert!(alias.enclosing_classes(&test.db, &module).is_empty());
    }

    #[test]
    fn matches_test_function_prefix_case_sensitively() {
        let test = CollectionTest::new(
            "/src/test_example.py",
            r#"
def testFunction(): ...
def Test_function(): ...
def TEST_FUNCTION(): ...

class TestClass:
    def testMethod(self): ...
    def Test_method(self): ...
    def TEST_METHOD(self): ...
"#,
        );

        assert_snapshot!(test.collected_tests(), @"
        info[pytest-collection]: Collected pytest test
         --> src/test_example.py:2:5
          |
        2 | def testFunction(): ...
          |     ^^^^^^^^^^^^

        info[pytest-collection]: Collected pytest test
         --> src/test_example.py:7:9
          |
        7 |     def testMethod(self): ...
          |         ^^^^^^^^^^
        ");
        // File-wide collection skips this name before checking individual bindings.
        assert!(pytest_test_for_binding(&test.db, test.function("Test_function")).is_none());
    }

    #[test]
    fn collects_generic_functions_and_classes() {
        let test = CollectionTest::new(
            "/src/test_example.py",
            r#"
def test_generic[T](): ...

class TestGeneric[T]:
    def test_generic_method[U](self): ...

    class TestNested[V]:
        def test_nested_generic[W](self): ...

def outer[T]():
    def test_local[U](): ...
"#,
        );

        assert_snapshot!(test.collected_tests(), @"
        info[pytest-collection]: Collected pytest test
         --> src/test_example.py:2:5
          |
        2 | def test_generic[T](): ...
          |     ^^^^^^^^^^^^

        info[pytest-collection]: Collected pytest test
         --> src/test_example.py:5:9
          |
        5 |     def test_generic_method[U](self): ...
          |         ^^^^^^^^^^^^^^^^^^^

        info[pytest-collection]: Collected pytest test
         --> src/test_example.py:8:13
          |
        8 |         def test_nested_generic[W](self): ...
          |             ^^^^^^^^^^^^^^^^^^^
        ");
    }

    #[test]
    fn collects_parametrized_generic_function_once() {
        let test = CollectionTest::new(
            "/src/test_example.py",
            r#"
import pytest

@pytest.mark.parametrize("value", [1, "foo"])
def test_generic[T](value: T) -> None: ...
"#,
        );

        assert_snapshot!(test.collected_tests(), @"
        info[pytest-collection]: Collected pytest test
         --> src/test_example.py:5:5
          |
        5 | def test_generic[T](value: T) -> None: ...
          |     ^^^^^^^^^^^^
        ");
    }

    #[test]
    fn treats_project_defined_unittest_test_case_as_an_ordinary_base() {
        // The project-local `unittest` package shadows the standard library. Inheriting from its
        // `unittest.case.TestCase` does not grant unittest collection: `Example` is excluded, while
        // `TestExample` is collected by name because it starts with `Test`.
        let db = pytest_db_with_files(&[
            (
                "/src/unittest/__init__.py",
                r#"
from .case import TestCase
"#,
            ),
            (
                "/src/unittest/case.py",
                r#"
class TestCase: ...
"#,
            ),
            (
                "/src/test_example.py",
                r#"
from unittest import TestCase

class Example(TestCase):
    def test_not_collected(self): ...

class TestExample(TestCase):
    def test_pytest(self): ...
"#,
            ),
        ]);

        assert_snapshot!(collected_tests(&db, "/src/test_example.py"), @"
        info[pytest-collection]: Collected pytest test
         --> src/test_example.py:8:9
          |
        8 |     def test_pytest(self): ...
          |         ^^^^^^^^^^^
        ");
    }

    #[test]
    fn requires_a_default_test_module_name() {
        let test = CollectionTest::new(
            "/src/example.py",
            r#"
def test_example(): ...
"#,
        );

        assert_snapshot!(test.collected_tests(), @"No tests collected");
        // File-wide collection returns early without checking individual bindings.
        assert_eq!(
            pytest_test_for_binding(&test.db, test.function("test_example")),
            None
        );
    }

    #[test]
    fn rejects_custom_constructors() {
        let test = CollectionTest::new(
            "/src/test_example.py",
            r#"
class InitBase:
    def __init__(self): ...

class NewBase:
    def __new__(cls): ...

class TestOwnInit:
    def __init__(self): ...
    def test_own_init(self): ...

class TestInheritedInit(InitBase):
    def test_inherited_init(self): ...

class TestOwnNew:
    def __new__(cls): ...
    def test_own_new(self): ...

class TestInheritedNew(NewBase):
    def test_inherited_new(self): ...
"#,
        );

        assert_snapshot!(test.collected_tests(), @"No tests collected");
    }

    #[test]
    fn collects_only_remaining_bindings() {
        let test = CollectionTest::new(
            "/src/test_example.py",
            r#"
def test_redefined(): ...
test_original = original_alias = test_redefined
def test_redefined(): ...

def test_overwritten(): ...
test_overwritten = None

def test_unpacked_overwrite(): ...
test_unpacked_overwrite, other = None, 0

def test_deleted(): ...
del test_deleted

class TestOverwritten:
    def test_hidden(self): ...
TestOverwritten = None

class TestMethods:
    def test_redefined_method(self): ...
    def test_redefined_method(self): ...

if False:
    def test_unreachable(): ...
"#,
        );

        assert_snapshot!(test.collected_tests(), @"
        info[pytest-collection]: Collected pytest test
         --> src/test_example.py:3:1
          |
        2 | def test_redefined(): ...
          |     --------------
        3 | test_original = original_alias = test_redefined
          | ^^^^^^^^^^^^^

        info[pytest-collection]: Collected pytest test
         --> src/test_example.py:4:5
          |
        4 | def test_redefined(): ...
          |     ^^^^^^^^^^^^^^

        info[pytest-collection]: Collected pytest test
          --> src/test_example.py:21:9
           |
        21 |     def test_redefined_method(self): ...
           |         ^^^^^^^^^^^^^^^^^^^^^
        ");
        // Check the original definition, which file-wide collection never visits.
        assert!(pytest_test_for_binding(&test.db, test.function("test_redefined")).is_none());
    }

    #[test]
    fn collects_function_aliases_and_imports() {
        let db = pytest_db_with_files(&[
            (
                "/src/helpers.py",
                r#"
def external_function(): ...
"#,
            ),
            (
                "/src/reexport.py",
                r#"
from helpers import external_function as forwarded
"#,
            ),
            (
                "/src/test_example.py",
                r#"
from helpers import external_function as test_imported
from reexport import forwarded as test_reexported

def local_function(): ...
test_unpacked_alias, _ = local_function, 0
test_annotated_alias: object = local_function
local_function = None

class TestMethods:
    test_imported_method = test_imported
"#,
            ),
        ]);

        assert_snapshot!(collected_tests(&db, "/src/test_example.py"), @"
        info[pytest-collection]: Collected pytest test
         --> src/test_example.py:2:42
          |
        2 | from helpers import external_function as test_imported
          |                                          ^^^^^^^^^^^^^
          |
         ::: src/helpers.py:2:5
          |
        2 | def external_function(): ...
          |     -----------------

        info[pytest-collection]: Collected pytest test
         --> src/test_example.py:3:35
          |
        3 | from reexport import forwarded as test_reexported
          |                                   ^^^^^^^^^^^^^^^
          |
         ::: src/helpers.py:2:5
          |
        2 | def external_function(): ...
          |     -----------------

        info[pytest-collection]: Collected pytest test
         --> src/test_example.py:6:1
          |
        5 | def local_function(): ...
          |     --------------
        6 | test_unpacked_alias, _ = local_function, 0
          | ^^^^^^^^^^^^^^^^^^^

        info[pytest-collection]: Collected pytest test
         --> src/test_example.py:7:1
          |
        5 | def local_function(): ...
          |     --------------
        6 | test_unpacked_alias, _ = local_function, 0
        7 | test_annotated_alias: object = local_function
          | ^^^^^^^^^^^^^^^^^^^^

        info[pytest-collection]: Collected pytest test
          --> src/test_example.py:11:5
           |
        11 |     test_imported_method = test_imported
           |     ^^^^^^^^^^^^^^^^^^^^
           |
          ::: src/helpers.py:2:5
           |
         2 | def external_function(): ...
           |     -----------------
        ");
    }

    #[test]
    fn honors_module_opt_out() {
        let test = CollectionTest::new(
            "/src/test_example.py",
            r#"
__test__: bool = True
__test__ = False
def test_example(): ...
"#,
        );
        assert_snapshot!(test.collected_tests(), @"No tests collected");
        // File-wide collection returns early without checking individual bindings.
        assert!(pytest_test_for_binding(&test.db, test.function("test_example")).is_none());
    }

    #[test]
    fn honors_inherited_class_opt_outs() {
        let test = CollectionTest::new(
            "/src/test_example.py",
            r#"
import unittest

class TestDisabled:
    __test__ = False
    def test_disabled(self): ...

class TestInherited(TestDisabled):
    def test_inherited(self): ...

class TestEnabled(TestDisabled):
    __test__ = True
    def test_enabled(self): ...

class DisabledUnit(unittest.TestCase):
    __test__ = False
    def test_disabled_unit(self): ...
"#,
        );
        assert_snapshot!(test.collected_tests(), @"
        info[pytest-collection]: Collected pytest test
          --> src/test_example.py:13:9
           |
        13 |     def test_enabled(self): ...
           |         ^^^^^^^^^^^^
        ");
    }

    #[test]
    fn excludes_abstract_test_classes() {
        let test = CollectionTest::new(
            "/src/test_example.py",
            r#"
from abc import ABC, abstractmethod
from typing import Protocol
import unittest

class TestAbstract(ABC):
    @abstractmethod
    def value(self): ...
    def test_abstract(self): ...

class TestConcrete(TestAbstract):
    def value(self): return 1
    def test_concrete(self): ...

class AbstractUnit(unittest.TestCase, TestAbstract):
    def test_abstract_unit(self): ...

class TestABCWithoutAbstractMethods(ABC):
    def test_concrete_abc(self): ...

class TestWithoutABCMeta:
    @abstractmethod
    def test_without_abcmeta(self): ...

class ImplicitlyAbstract(Protocol):
    def value(self) -> int: ...

class TestImplicitlyAbstract(ImplicitlyAbstract):
    def test_implicitly_abstract(self): ...
"#,
        );
        assert_snapshot!(test.collected_tests(), @"
        info[pytest-collection]: Collected pytest test
          --> src/test_example.py:13:9
           |
        13 |     def test_concrete(self): ...
           |         ^^^^^^^^^^^^^

        info[pytest-collection]: Collected pytest test
          --> src/test_example.py:19:9
           |
        19 |     def test_concrete_abc(self): ...
           |         ^^^^^^^^^^^^^^^^^

        info[pytest-collection]: Collected pytest test
          --> src/test_example.py:23:9
           |
        23 |     def test_without_abcmeta(self): ...
           |         ^^^^^^^^^^^^^^^^^^^^

        info[pytest-collection]: Collected pytest test
          --> src/test_example.py:29:9
           |
        29 |     def test_implicitly_abstract(self): ...
           |         ^^^^^^^^^^^^^^^^^^^^^^^^
        ");
    }

    #[test]
    fn excludes_known_property_decorators() {
        let test = CollectionTest::new(
            "/src/test_example.py",
            r#"
from builtins import property as descriptor
import unittest

@descriptor
def helper(self): ...
test_getter = helper.fget
test_property = helper

class TestDescriptors:
    @descriptor
    def test_data(self): return 42

    @staticmethod
    @descriptor
    def test_wrapped_data(self): return 42

    @staticmethod
    def test_staticmethod(): ...

    @classmethod
    def test_classmethod(cls): ...

class UnitDescriptors(unittest.TestCase):
    @descriptor
    def test_unit_data(self): return 42

def property[F](function: F) -> F:
    return function

@property
def test_custom_property_decorator(): ...
"#,
        );
        assert_snapshot!(test.collected_tests(), @"
        info[pytest-collection]: Collected pytest test
         --> src/test_example.py:7:1
          |
        6 | def helper(self): ...
          |     ------
        7 | test_getter = helper.fget
          | ^^^^^^^^^^^

        info[pytest-collection]: Collected pytest test
          --> src/test_example.py:19:9
           |
        19 |     def test_staticmethod(): ...
           |         ^^^^^^^^^^^^^^^^^

        info[pytest-collection]: Collected pytest test
          --> src/test_example.py:22:9
           |
        22 |     def test_classmethod(cls): ...
           |         ^^^^^^^^^^^^^^^^

        info[pytest-collection]: Collected pytest test
          --> src/test_example.py:32:5
           |
        32 | def test_custom_property_decorator(): ...
           |     ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
        ");
    }

    #[test]
    fn collects_unittest_run_test_only_without_named_tests() {
        let test = CollectionTest::new(
            "/src/test_example.py",
            r#"
import unittest

def runTest(): ...
class TestOrdinary:
    def runTest(self): ...

class Fallback(unittest.TestCase):
    def runTest(self): ...

class Named(unittest.TestCase):
    def test_named(self): ...
    def runTest(self): ...

class Inherited(Named):
    def runTest(self): ...

class NonCallable(unittest.TestCase):
    test_data = None
    @property
    def test_property(self): return 1
    def runTest(self): ...
"#,
        );
        assert_snapshot!(test.collected_tests(), @"
        info[pytest-collection]: Collected unittest test
         --> src/test_example.py:9:9
          |
        9 |     def runTest(self): ...
          |         ^^^^^^^

        info[pytest-collection]: Collected unittest test
          --> src/test_example.py:12:9
           |
        12 |     def test_named(self): ...
           |         ^^^^^^^^^^

        info[pytest-collection]: Collected unittest test
          --> src/test_example.py:22:9
           |
        22 |     def runTest(self): ...
           |         ^^^^^^^
        ");
    }

    struct CollectionTest {
        db: TestDb,
        path: &'static str,
    }

    impl CollectionTest {
        fn new(path: &'static str, source: &'static str) -> Self {
            Self {
                db: pytest_db(path, source),
                path,
            }
        }

        fn program_file(&self) -> ProgramFile<'_> {
            let file = system_path_to_file(&self.db, self.path).expect("test file should exist");
            self.db.program_file(file)
        }

        fn function<'db>(&'db self, selector: &str) -> Definition<'db> {
            let file = self.program_file();
            let module = parsed_module(&self.db, file.python_file(&self.db)).load(&self.db);
            let function = find_function(module.suite(), selector).expect("test function exists");
            semantic_index(&self.db, file).expect_single_definition(&self.db, function)
        }

        fn collected_tests(&self) -> String {
            collected_tests(&self.db, self.path)
        }
    }

    fn find_function<'ast>(
        statements: &'ast [ast::Stmt],
        selector: &str,
    ) -> Option<&'ast ast::StmtFunctionDef> {
        if let Some((class_name, nested)) = selector.split_once('.') {
            return statements.iter().find_map(|statement| {
                let class = statement.as_class_def_stmt()?;
                (class.name.as_str() == class_name)
                    .then(|| find_function(&class.body, nested))
                    .flatten()
            });
        }

        statements.iter().find_map(|statement| {
            statement
                .as_function_def_stmt()
                .filter(|function| function.name.as_str() == selector)
        })
    }

    fn pytest_db(path: &'static str, source: &'static str) -> TestDb {
        pytest_db_with_files(&[(path, source)])
    }

    /// Each test's node id after its file, `Class::Nested::test`, as [`super::collected_pytest_tests`]
    /// names it.
    fn node_ids(db: &TestDb, path: &str) -> Vec<String> {
        super::collected_pytest_tests(db, program_file(db, path))
            .into_iter()
            .map(|test| {
                test.classes
                    .iter()
                    .map(|class| class.name.as_str())
                    .chain(std::iter::once(test.name.as_str()))
                    .collect::<Vec<_>>()
                    .join("::")
            })
            .collect()
    }

    #[test]
    fn names_each_test_under_every_class_it_is_collected_in() {
        let db = pytest_db(
            "/src/test_example.py",
            r#"
class TestA:
    def test_method(self): ...

    class TestNested:
        def test_deep(self): ...

def outer():
    def test_inner(): ...

def test_after(): ...
"#,
        );

        assert_eq!(
            node_ids(&db, "/src/test_example.py"),
            [
                "TestA::test_method",
                "TestA::TestNested::test_deep",
                "test_after"
            ]
        );
    }

    #[test]
    fn collects_a_basedpython_test_module_under_its_own_name() {
        let db = pytest_db(
            "/src/test_example.by",
            r#"
class TestA:
    def test_method(self): ...

def test_function(): ...
"#,
        );

        assert_eq!(
            node_ids(&db, "/src/test_example.by"),
            ["TestA::test_method", "test_function"]
        );
    }

    #[test]
    fn a_basedpython_module_not_named_like_a_test_holds_none() {
        let db = pytest_db("/src/main.by", "def test_function(): ...\n");

        assert!(node_ids(&db, "/src/main.by").is_empty());
    }

    fn pytest_db_with_files(files: &[(&'static str, &'static str)]) -> TestDb {
        let builder = TestDbBuilder::new()
            .with_third_party_packages()
            .with_file(
                "/.venv/lib/python3.13/site-packages/_pytest/__init__.pyi",
                r#"
"#,
            )
            .with_file(
                "/.venv/lib/python3.13/site-packages/_pytest/fixtures.pyi",
                r#"
from typing import Any, Callable

def fixture(function: Callable[..., Any] | None = ...) -> Any: ...
"#,
            )
            .with_file(
                "/.venv/lib/python3.13/site-packages/pytest/__init__.pyi",
                r#"
from typing import Callable
from _pytest.fixtures import fixture as fixture

class MarkGenerator:
    def parametrize[F](self, argnames: str, argvalues: object) -> Callable[[F], F]: ...

mark: MarkGenerator
"#,
            );
        files
            .iter()
            .fold(builder, |builder, (path, source)| {
                builder.with_file(path, source)
            })
            .build()
            .expect("valid pytest test database")
    }

    fn collected_tests(db: &TestDb, path: &str) -> String {
        let file = program_file(db, path);
        let tests = pytest_tests_in_file(db, file);
        if tests.is_empty() {
            return "No tests collected".to_owned();
        }

        let module = parsed_module(db, file.python_file(db)).load(db);
        // Render one diagnostic per result so the snapshot preserves collection order.
        let diagnostics = tests
            .iter()
            .map(|test| {
                let kind = match test.kind {
                    PytestTestKind::Pytest => "pytest",
                    PytestTestKind::StdlibUnittest => "unittest",
                };
                let mut diagnostic = Diagnostic::new(
                    DiagnosticId::lint("pytest-collection"),
                    Severity::Info,
                    format_args!("Collected {kind} test"),
                );
                let range = match test.binding.kind(db) {
                    DefinitionKind::ImportFrom(import) => {
                        let alias = import.alias(&module);
                        FileRange::new(
                            test.binding.file(db),
                            alias.asname.as_ref().unwrap_or(&alias.name).range(),
                        )
                    }
                    _ => test.binding.focus_range(db, &module),
                };
                diagnostic.annotate(Annotation::primary(range.into()));
                if test.binding != test.function {
                    let module = parsed_module(db, test.function.python_file(db)).load(db);
                    diagnostic.annotate(Annotation::secondary(
                        test.function.focus_range(db, &module).into(),
                    ));
                }
                diagnostic
            })
            .collect::<Vec<_>>();

        FullRenderer::new(
            db,
            &DisplayDiagnosticConfig::new(ProgramIdentity::BASEDPYTHON).context(0),
        )
        .display(&diagnostics)
        .to_string()
        .replace('\\', "/")
    }

    fn program_file<'db>(db: &'db TestDb, path: &str) -> ProgramFile<'db> {
        let file = system_path_to_file(db, path).expect("test file should exist");
        db.program_file(file)
    }

    #[test]
    fn matches_like_fnmatch() {
        use super::fnmatch;

        assert!(fnmatch("test_a.py", "test_*.py"));
        assert!(fnmatch("a_test.py", "*_test.py"));
        assert!(!fnmatch("test_a.pyc", "test_*.py"));
        assert!(fnmatch("dir/test_a.py", "*/test_*.py"), "`*` matches `/`");
        assert!(fnmatch("a", "?"));
        assert!(!fnmatch("ab", "?"));
        assert!(fnmatch("b", "[abc]"));
        assert!(!fnmatch("d", "[abc]"));
        assert!(fnmatch("d", "[!abc]"));
        assert!(fnmatch("m", "[a-z]"));
        assert!(!fnmatch("m", "[z-a]"), "a reversed range holds nothing");
        assert!(fnmatch("]", "[]]"));
        assert!(fnmatch("[", "["), "an unclosed `[` is itself");
        assert!(fnmatch("Test", "Test*"));
        assert!(!fnmatch("test", "Test*"), "matching is by case");
        assert!(fnmatch("aXbYc", "a*b*c"));
        assert!(!fnmatch("aXbY", "a*b*c"));
    }
}
