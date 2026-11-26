//! what the tests that may ask for a fixture could give it for a name its own lookup misses
//!
//! pytest resolves the requests of a fixture against the test that asks for it, not against the
//! module that declares the fixture. a `conftest.py` fixture may request a fixture only a test
//! module below it declares:
//!
//! ```py
//! # tests/conftest.py
//! @pytest.fixture
//! def needs_local(local_only): ...
//!
//! # tests/test_one.py
//! @pytest.fixture
//! def local_only(): ...
//!
//! def test_it(needs_local): ...  # passes
//! ```
//!
//! so a request a fixture's own lookup misses is missing only when no module whose tests may ask
//! for the fixture could give them the name: a fixture of that name, a direct parametrization of
//! it, or a plugin. the modules that may ask for a fixture are
//!
//! - its own module, for a test module's fixture, with the classes it defines
//! - every module below its directory, for a `conftest.py` fixture
//! - any module that holds the fixture without declaring it: imports it, or holds a class that
//!   inherits it, or binds a name to something that may be it
//!
//! a plugin's fixture serves every session that registers the plugin, so a request of its that the
//! plugin's own module does not answer is never decided (see [`super::lookup_fixture`])
//!
//! the modules are found by walking the directories pytest may collect from: the fixture's own
//! directory, and the project's first-party roots for the modules that hold the fixture elsewhere.
//! pytest does not collect from a virtual environment, which holds a `pyvenv.cfg`, unless run with
//! `--collect-in-virtualenv`, an option of the invocation

use ruff_db::files::{
    File, FilePath, directory_listing, system_path_to_directory, system_path_to_file,
};
use ruff_db::parsed::parsed_module;
use ruff_python_ast::name::Name;
use ty_python_core::definition::Definition;
use ty_python_core::scope::FileScopeId;
use ty_python_core::{
    Program, ProgramFile, global_scope, place_table, semantic_index, use_def_map,
};

use super::fixtures::{
    FixtureNameCandidate, FixtureSearchScope, NamePattern, PluginFixtures, UnreadFixtures,
    enclosing_classes, fixture_declaration, fixture_name_candidates,
    fixtures_declared_in_functions, has_unresolved_star_import, may_provide_any_fixture,
    module_binding_may_hold_unread_fixture, plugin_fixtures, unread_fixtures,
};
use super::generated::{GeneratedArguments, class_generated_arguments, module_generated_arguments};
use super::plugins::binds_symbol;
use super::{
    COLLECTED_EXTENSIONS, is_mark, is_unreadable_parametrize, parametrize_marker,
    pytestmark_direct_names, searched_conftests,
};
use crate::Db;
use crate::types::infer::original_class_type;
use crate::types::{ClassBase, FunctionType, ProgramEnvironment};

/// the names a module may give a test it holds without the fixture lookup of another module
/// seeing them
#[derive(Debug, Default, Clone, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct Supplies {
    /// any name
    any: bool,
    names: Vec<Name>,
    patterns: Vec<NamePattern>,
}

impl Supplies {
    pub(super) fn may_supply(&self, name: &Name) -> bool {
        self.any
            || self.names.contains(name)
            || self.patterns.iter().any(|pattern| pattern.matches(name))
    }

    fn name(&mut self, name: &Name) {
        if !self.names.contains(name) {
            self.names.push(name.clone());
        }
    }

    fn pattern(&mut self, pattern: &NamePattern) {
        if !self.patterns.contains(pattern) {
            self.patterns.push(pattern.clone());
        }
    }

    fn generated(&mut self, arguments: Option<&GeneratedArguments>) {
        match arguments {
            Some(GeneratedArguments::Names(names)) => {
                for name in names {
                    self.name(name);
                }
            }
            Some(GeneratedArguments::Any) => self.any = true,
            None => {}
        }
    }

    fn unread(&mut self, unread: &UnreadFixtures) {
        self.any |= unread.any_name;
        for name in &unread.names {
            self.name(name);
        }
        for pattern in &unread.patterns {
            self.pattern(pattern);
        }
    }

    fn pytestmark(&mut self, names: Option<Vec<Name>>) {
        match names {
            Some(names) => {
                for name in &names {
                    self.name(name);
                }
            }
            None => self.any = true,
        }
    }

    fn extend(&mut self, other: &Self) {
        self.any |= other.any;
        for name in &other.names {
            self.name(name);
        }
        for pattern in &other.patterns {
            self.pattern(pattern);
        }
    }

    fn shrink_to_fit(&mut self) {
        self.names.shrink_to_fit();
        self.patterns.shrink_to_fit();
    }
}

/// what one module may give the tests it holds, and which fixtures declared elsewhere it holds
#[derive(Debug, Default, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct ModuleSupplies<'db> {
    /// what the module itself gives every test it holds
    module: Supplies,
    /// what each class gives the tests collected from it
    classes: Box<[ClassSupplies<'db>]>,
    /// what the module and its classes give together
    all: Supplies,
    /// the fixtures declared in other modules that the module or one of its classes exposes
    foreign: Box<[Definition<'db>]>,
    /// whether a binding of the module or of one of its classes may hold a fixture the model does
    /// not read, which may be one declared in another module
    holds_unread: bool,
}

/// what one class gives the tests collected from it
#[derive(Debug, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
struct ClassSupplies<'db> {
    /// the classes whose fixtures those tests see: the hierarchy of the class and of each class it
    /// is defined in. `None` when one is not statically known
    sees: Option<Box<[Definition<'db>]>>,
    supplies: Supplies,
}

impl<'db> ModuleSupplies<'db> {
    /// whether the module may hold the fixture `fixture` declares, declared in another module
    fn may_hold(&self, fixture: Definition<'db>) -> bool {
        self.holds_unread || self.foreign.contains(&fixture)
    }

    /// whether a test of the module that may ask for a fixture of the class `class`, or of the
    /// module itself when `class` is `None`, may be given `name`
    fn may_supply_to(&self, class: Option<Definition<'db>>, name: &Name) -> bool {
        let Some(class) = class else {
            return self.all.may_supply(name);
        };
        self.module.may_supply(name)
            || self.classes.iter().any(|supplies| {
                supplies
                    .sees
                    .as_ref()
                    .is_none_or(|sees| sees.contains(&class))
                    && supplies.supplies.may_supply(name)
            })
    }
}

/// what `file` may give the tests it holds: the fixtures it and its classes expose or may bind,
/// the names its marks, `pytestmark` and `pytest_generate_tests` hooks parametrize directly, and
/// anything at all when it names plugins in `pytest_plugins`
///
/// like [`directory_supplies`], it starts a fixpoint from a module that may supply anything
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _| ModuleSupplies {
        all: Supplies { any: true, ..Supplies::default() },
        module: Supplies { any: true, ..Supplies::default() },
        holds_unread: true,
        ..ModuleSupplies::default()
    },
    heap_size = ruff_memory_usage::heap_size,
)]
pub(super) fn module_supplies<'db>(db: &'db dyn Db, file: ProgramFile<'db>) -> ModuleSupplies<'db> {
    let env = &ProgramEnvironment::from_file(file);
    let index = semantic_index(db, file);
    let module = parsed_module(db, file.python_file(db)).load(db);
    let mut foreign: Vec<Definition<'db>> = Vec::new();
    let mut holds_unread = false;
    let mut expose = |supplies: &mut Supplies, candidates: &[FixtureNameCandidate<'db>]| {
        for exposure in candidates
            .iter()
            .flat_map(|candidate| &*candidate.exposures)
        {
            supplies.name(exposure.name());
            if exposure.fixture().program_file(db) != file && !foreign.contains(&exposure.fixture())
            {
                foreign.push(exposure.fixture());
            }
        }
    };

    let mut supplies = Supplies::default();
    let module_scope = global_scope(db, file);
    expose(&mut supplies, fixture_name_candidates(db, module_scope));
    // a module's other bindings are read as its fixture lookup reads them
    let table = place_table(db, module_scope);
    for (symbol, bindings) in use_def_map(db, module_scope).all_end_of_scope_symbol_bindings() {
        let name = table.symbol(symbol).name();
        if bindings
            .filter_map(|binding| binding.binding.definition())
            .any(|definition| module_binding_may_hold_unread_fixture(db, definition, name))
        {
            supplies.name(name);
            holds_unread = true;
        }
    }
    supplies.unread(fixtures_declared_in_functions(db, file));
    if has_unresolved_star_import(db, file, module.suite()) {
        supplies.any = true;
        holds_unread = true;
    }
    // the plugins `pytest_plugins` names register while the module is collected
    supplies.any |= binds_symbol(db, file, "pytest_plugins");
    supplies.pytestmark(pytestmark_direct_names(db, env, module_scope));
    supplies.generated(module_generated_arguments(db, file).as_ref());

    let mut classes: Vec<(FileScopeId, ClassSupplies<'db>)> = Vec::new();
    for scope in index.scope_ids() {
        let file_scope = scope.file_scope_id(db);
        let node = index.scope(file_scope).node();
        if let Some(function) = node.as_function() {
            // a function's marks parametrize the tests of the class it is defined in
            let definition = index.expect_single_definition(function);
            let parent = index.parent_scope_id(file_scope);
            let mut marked = Supplies::default();
            for decorator in &function.node(&module).decorator_list {
                if let Some(marker) = parametrize_marker(db, env, definition, decorator) {
                    for name in marker.direct_names() {
                        marked.name(&name);
                    }
                } else if is_unreadable_parametrize(db, env, definition, decorator) {
                    marked.any = true;
                }
            }
            match classes.iter_mut().find(|(class, _)| Some(*class) == parent) {
                Some((_, class)) => class.supplies.extend(&marked),
                None => supplies.extend(&marked),
            }
            continue;
        }
        let Some(class_ref) = node.as_class() else {
            continue;
        };
        let definition = index.expect_single_definition(class_ref);
        let mut class_supplies = Supplies::default();
        let Some(class) = original_class_type(db, definition) else {
            class_supplies.any = true;
            holds_unread = true;
            classes.push((
                file_scope,
                ClassSupplies {
                    sees: None,
                    supplies: class_supplies,
                },
            ));
            continue;
        };
        let search_scope = FixtureSearchScope::Class(class);
        for body in search_scope.scopes(db) {
            expose(&mut class_supplies, fixture_name_candidates(db, body));
            let unread = unread_fixtures(db, body);
            holds_unread |=
                unread.any_name || !unread.names.is_empty() || !unread.patterns.is_empty();
            class_supplies.unread(unread);
        }
        if may_provide_any_fixture(db, search_scope) {
            class_supplies.any = true;
            holds_unread = true;
        }
        class_supplies.generated(class_generated_arguments(db, class).as_ref());
        class_supplies.pytestmark(pytestmark_direct_names(db, env, scope));
        for decorator in &class_ref.node(&module).decorator_list {
            if let Some(marker) = parametrize_marker(db, env, definition, decorator) {
                for name in marker.direct_names() {
                    class_supplies.name(&name);
                }
            } else if !is_mark(db, env, definition, decorator)
                || is_unreadable_parametrize(db, env, definition, decorator)
            {
                // a decorator may give the class fixtures of any name
                class_supplies.any = true;
                holds_unread = true;
            }
        }
        classes.push((
            file_scope,
            ClassSupplies {
                sees: seen_classes(db, definition),
                supplies: class_supplies,
            },
        ));
    }

    let mut all = supplies.clone();
    let classes: Box<[ClassSupplies<'db>]> = classes
        .into_iter()
        .map(|(_, mut class)| {
            class.supplies.shrink_to_fit();
            all.extend(&class.supplies);
            class
        })
        .collect();
    supplies.shrink_to_fit();
    all.shrink_to_fit();
    ModuleSupplies {
        module: supplies,
        classes,
        all,
        foreign: foreign.into_boxed_slice(),
        holds_unread,
    }
}

/// the classes whose fixtures the tests collected from `class` see: its hierarchy, and the
/// hierarchy of each class it is defined in. `None` when one is not statically known
fn seen_classes<'db>(db: &'db dyn Db, class: Definition<'db>) -> Option<Box<[Definition<'db>]>> {
    let mut seen = Vec::new();
    for class in std::iter::once(class).chain(enclosing_classes(db, class)) {
        for base in original_class_type(db, class)?.iter_mro(db) {
            match base {
                ClassBase::Class(base) if base.is_object(db) => {}
                ClassBase::Class(base) => {
                    seen.push(base.static_class_literal(db)?.0.definition(db));
                }
                ClassBase::Protocol | ClassBase::Generic | ClassBase::TypedDict(_) => {}
                ClassBase::Any | ClassBase::Dynamic(_) | ClassBase::Divergent(_) => return None,
            }
        }
    }
    Some(seen.into_boxed_slice())
}

/// what the modules below one directory may give the tests they hold
#[derive(Debug, Default, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
struct DirectorySupplies<'db> {
    supplies: Supplies,
    /// the modules that may hold a fixture declared in another module
    holders: Box<[ProgramFile<'db>]>,
}

/// what the modules below `directory`, at any depth, may give the tests they hold, leaving out a
/// virtual environment's, which pytest does not collect
///
/// under inferred signatures a fixture's body asks what its parameters resolve to, and so what
/// the modules here may supply, while reading those modules infers their fixtures in turn. the
/// fixpoint starts from modules that may supply anything, which decides nothing
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _, _| DirectorySupplies {
        supplies: Supplies { any: true, ..Supplies::default() },
        holders: Box::default(),
    },
    heap_size = ruff_memory_usage::heap_size,
)]
fn directory_supplies<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
    directory: File,
) -> DirectorySupplies<'db> {
    let mut supplies = Supplies::default();
    let mut holders = Vec::new();
    let FilePath::System(path) = directory.path(db) else {
        return DirectorySupplies::default();
    };
    let Ok(listing) = directory_listing(db, path) else {
        return DirectorySupplies::default();
    };
    for (name, _) in listing.iter() {
        let child = path.join(name);
        if listing.entry_is_directory(db, path, name) {
            if name == "__pycache__"
                || directory_listing(db, &child)
                    .is_ok_and(|listing| listing.file_type("pyvenv.cfg").is_some())
            {
                continue;
            }
            let Ok(subdirectory) = system_path_to_directory(db, &child) else {
                continue;
            };
            let below = directory_supplies(db, program, subdirectory);
            supplies.extend(&below.supplies);
            holders.extend(below.holders.iter().copied());
        } else if child
            .extension()
            .is_some_and(|extension| COLLECTED_EXTENSIONS.contains(&extension))
            && let Ok(file) = system_path_to_file(db, &child)
        {
            let file = ProgramFile::new(db, file, program);
            let module = module_supplies(db, file);
            supplies.extend(&module.all);
            if module.holds_unread || !module.foreign.is_empty() {
                holders.push(file);
            }
        }
    }
    supplies.shrink_to_fit();
    DirectorySupplies {
        supplies,
        holders: holders.into_boxed_slice(),
    }
}

/// whether a test that may ask for the fixture `fixture` declares could be given `name` by
/// something the fixture's own lookup does not see (see the module docs)
pub(super) fn requesters_may_supply<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    fixture: FunctionType<'db>,
    name: &Name,
) -> bool {
    let definition = fixture.definition(db);
    // whatever gives a test the fixture's own name shadows the fixture, so that the test never
    // reaches its request
    if fixture_declaration(db, definition)
        .as_ref()
        .is_some_and(|declaration| declaration.is_named(fixture.name(db), name))
    {
        return false;
    }
    let file = env.program_file_of(db, fixture.file(db));
    let program = file.program(db);
    let Some(path) = file.file(db).path(db).as_system_path() else {
        return true;
    };
    let conftest_directory = path
        .file_stem()
        .is_some_and(|stem| stem == "conftest")
        .then(|| path.parent())
        .flatten();

    let served = match conftest_directory {
        Some(directory) => {
            let Ok(directory) = system_path_to_directory(db, directory) else {
                return true;
            };
            directory_supplies(db, program, directory)
                .supplies
                .may_supply(name)
        }
        // a class's fixture serves the tests of the classes that inherit it, and of the classes
        // defined in those
        None => {
            module_supplies(db, file).may_supply_to(enclosing_classes(db, definition).next(), name)
        }
    };
    if served {
        return true;
    }

    program
        .search_paths(db)
        .first_party_roots()
        .filter_map(|root| system_path_to_directory(db, root).ok())
        .flat_map(|root| {
            directory_supplies(db, program, root)
                .holders
                .iter()
                .copied()
        })
        .filter(|holder| {
            *holder != file
                && !conftest_directory.is_some_and(|directory| {
                    holder
                        .file(db)
                        .path(db)
                        .as_system_path()
                        .is_some_and(|holder| holder.starts_with(directory))
                })
        })
        .any(|holder| {
            module_supplies(db, holder).may_hold(definition)
                && holder_may_supply(db, holder, name, definition)
        })
}

/// whether a test of `holder`, a module holding a fixture declared elsewhere, may be given `name`:
/// by the module itself, a `conftest.py` that applies to it, or a plugin of its session
fn holder_may_supply<'db>(
    db: &'db dyn Db,
    holder: ProgramFile<'db>,
    name: &Name,
    requester: Definition<'db>,
) -> bool {
    module_supplies(db, holder).all.may_supply(name)
        || searched_conftests(db, holder)
            .iter()
            .any(|(conftest, _)| module_supplies(db, *conftest).all.may_supply(name))
        || !matches!(
            plugin_fixtures(db, holder, name, Some(requester)),
            PluginFixtures::Missing
        )
}

/// the modules of the project that may hold the fixture `fixture` declares, declared in another
/// module: those that import it, hold a class that inherits it or bind a name to something that may
/// be it
pub(super) fn modules_holding<'db>(
    db: &'db dyn Db,
    fixture: Definition<'db>,
) -> Vec<ProgramFile<'db>> {
    let file = fixture.program_file(db);
    let program = file.program(db);
    let mut holders = Vec::new();
    for root in program
        .search_paths(db)
        .first_party_roots()
        .filter_map(|root| system_path_to_directory(db, root).ok())
    {
        for holder in &directory_supplies(db, program, root).holders {
            if *holder != file
                && !holders.contains(holder)
                && module_supplies(db, *holder).may_hold(fixture)
            {
                holders.push(*holder);
            }
        }
    }
    holders
}
