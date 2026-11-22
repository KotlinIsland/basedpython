//! the plugins pytest registers for a session, in the order fixture lookup searches them
//!
//! pytest looks a fixture up among the plugins registered for the session after the test's
//! class, module and `conftest.py` files. among plugins, the one registered last wins
//! (`FixtureManager._register_fixture` keeps plugin fixtures in registration order, and
//! `getfixturedefs` picks the last). a session registers, in order:
//!
//! 1. the core plugins named by `_pytest.config.default_plugins`
//! 2. every plugin a `-p <name>` in the configuration's `addopts` names
//! 3. the plugins of the `pytest11` entry points of the installed distributions, unless
//!    `--disable-plugin-autoload` is given
//! 4. the plugins the `pytest_plugins` of each initial `conftest.py` names, outermost first
//! 5. `_pytest.legacypath`'s `LegacyTmpdirPlugin`, registered while pytest is configured
//! 6. the plugins the test module's own `pytest_plugins` names, when it is collected
//!
//! registering any plugin module also registers the plugins its own `pytest_plugins` names
//!
//! a `-p no:<name>` stops a plugin from registering under that name. one already registered, as
//! every core plugin is before `addopts` is read, is unregistered but keeps its fixtures: the
//! `pytest_plugin_registered` hook that collects them is historic, so the fixture manager, which
//! registers last, still receives it for every plugin there ever was
//!
//! `importlib.metadata` yields the entry points in the order the filesystem lists each search
//! path, which nothing records, so the entry-point plugins form one group whose fixtures are
//! equally viable rather than an order the checker would have to guess
//!
//! a plugin the checker cannot read — an entry point or plugin name it cannot resolve to a module
//! or class, a `pytest_plugins` that is not a static list of names, or a `pytest_generate_tests`
//! hook, which supplies arguments that are no fixture — leaves the session's fixtures
//! undetermined, and [`SessionPlugins::unreadable`] says which

use ruff_db::files::{directory_listing, system_path_to_file};
use ruff_db::parsed::{ParsedModuleRef, parsed_module};
use ruff_db::system::SystemPath;
use ruff_python_ast as ast;
use rustc_hash::{FxHashMap, FxHashSet};
use ty_module_resolver::{
    EntryPoint, KnownModule, ModuleName, entry_point_index, file_to_module,
    resolve_real_module_confident,
};
use ty_python_core::definition::{Definition, DefinitionKind};
use ty_python_core::symbol::Symbol;
use ty_python_core::{Program, ProgramFile, global_scope, place_table};

use super::COLLECTED_EXTENSIONS;
use super::config::{ConfiguredControls, PluginArgument, pytest_configurations};
use super::fixtures::end_of_scope_definition;
use crate::Db;
use crate::types::infer::original_class_type;
use crate::types::{ClassBase, ClassLiteral};

/// the entry-point group pytest loads its plugins from
const PYTEST_ENTRY_POINT_GROUP: &str = "pytest11";

/// a registered plugin object whose attributes pytest searches for fixtures
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(super) enum PluginScope<'db> {
    /// a module registered as a plugin
    Module(ProgramFile<'db>),
    /// a class, or an instance of one, registered as a plugin
    Class(ClassLiteral<'db>),
}

/// the plugins registered for a session
#[derive(Debug, Default, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct SessionPlugins<'db> {
    /// the plugins in groups, latest registration first. an earlier group shadows a later one;
    /// the plugins within one group were registered in an order nothing records
    groups: Box<[Box<[PluginScope<'db>]>]>,
    /// the first plugin the session may register that the checker cannot read
    unreadable: Option<UnreadablePlugin>,
}

impl<'db> SessionPlugins<'db> {
    /// the plugins in groups, latest registration first
    pub(super) fn groups(&self) -> impl Iterator<Item = &[PluginScope<'db>]> {
        self.groups.iter().map(AsRef::as_ref)
    }

    /// why some fixture of the session cannot be known, if one cannot
    pub(super) fn unreadable(&self) -> Option<&UnreadablePlugin> {
        self.unreadable.as_ref()
    }

    /// the module of every registered plugin
    pub(super) fn files(&self, db: &'db dyn Db) -> impl Iterator<Item = ProgramFile<'db>> {
        self.groups.iter().flatten().map(move |scope| match scope {
            PluginScope::Module(file) => *file,
            PluginScope::Class(class) => class.program_file(db),
        })
    }
}

/// a plugin the session may register whose fixtures the checker cannot read
#[derive(Debug, Clone, Eq, PartialEq, get_size2::GetSize)]
pub(super) enum UnreadablePlugin {
    /// the configuration file holds pytest configuration the checker cannot read
    Configuration,
    /// `_pytest.config.default_plugins` is not a static list of names
    CorePlugins,
    /// a core plugin that does not resolve to a module
    CorePlugin(Box<str>),
    /// a plugin named by `-p` or `pytest_plugins` that resolves to neither an entry point nor a
    /// module
    Name(Box<str>),
    /// a `pytest11` entry point whose object does not resolve to a module or class
    EntryPoint(Box<str>),
    /// a module whose `pytest_plugins` is not a static list of names
    PluginsAttribute(Box<str>),
    /// a module with a `pytest_generate_tests` hook, which can supply any argument of a test
    GeneratesArguments(Box<str>),
    /// a `conftest.py` that some runs load, and that names plugins
    ConftestElsewhere(Box<str>),
}

impl std::fmt::Display for UnreadablePlugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Configuration => f.write_str("the pytest configuration file cannot be read"),
            Self::CorePlugins => f.write_str("pytest's `default_plugins` is not static"),
            Self::CorePlugin(name) => write!(f, "the core plugin `{name}` does not resolve"),
            Self::Name(name) => write!(f, "the plugin `{name}` does not resolve"),
            Self::EntryPoint(name) => {
                write!(f, "the `pytest11` entry point `{name}` does not resolve")
            }
            Self::PluginsAttribute(module) => {
                write!(
                    f,
                    "`{module}.pytest_plugins` is not a static list of plugin names"
                )
            }
            Self::ConftestElsewhere(path) => write!(f, "`{path}` is loaded by some runs only"),
            Self::GeneratesArguments(module) => {
                write!(
                    f,
                    "`{module}.pytest_generate_tests` can supply any argument"
                )
            }
        }
    }
}

/// the sessions that may run `request_file`, one for each configuration pytest may use for it
/// (see [`pytest_configurations`]), nearest first, and never empty
///
/// the first is the session of a run that names the file itself. a run of a directory above it
/// may use a configuration further out, which blocks or loads other plugins
#[salsa::tracked(returns(deref), heap_size=ruff_memory_usage::heap_size)]
pub(super) fn session_plugins<'db>(
    db: &'db dyn Db,
    request_file: ProgramFile<'db>,
) -> Box<[SessionPlugins<'db>]> {
    // a file with no directory, such as an unsaved one, has neither configuration nor conftests
    let Some(directory) = request_file
        .file(db)
        .path(db)
        .as_system_path()
        .and_then(SystemPath::parent)
    else {
        return Box::new([session(db, request_file, &ConfiguredControls::Default, &[])]);
    };

    let project_root = request_file
        .program(db)
        .search_paths(db)
        .first_party_roots()
        .filter(|root| directory.starts_with(*root))
        .min_by_key(|root| root.components().count());
    pytest_configurations(db, directory, project_root)
        .iter()
        .map(|configuration| {
            let stop = configuration.directory.as_deref();
            let conftests = initial_conftests(db, request_file.program(db), directory, stop);
            let mut session = session(db, request_file, &configuration.controls, &conftests);
            if session.unreadable.is_none()
                && let Some(conftest) =
                    initial_conftest_elsewhere(db, request_file, directory, stop)
            {
                session.unreadable = Some(UnreadablePlugin::ConftestElsewhere(conftest));
            }
            session
        })
        .collect()
}

/// the session that runs `request_file` under one configuration
fn session<'db>(
    db: &'db dyn Db,
    request_file: ProgramFile<'db>,
    controls: &ConfiguredControls<'db>,
    conftests: &[ProgramFile<'db>],
) -> SessionPlugins<'db> {
    let mut session = Session::new(db, request_file.program(db));
    session.register_core_plugins();

    let disables_autoload = match controls {
        ConfiguredControls::Default => false,
        ConfiguredControls::Read(controls) => {
            for argument in &controls.arguments {
                match argument {
                    PluginArgument::Block(name) => session.block_argument(name),
                    PluginArgument::Load(name) => session.load_argument(name),
                }
            }
            controls.disables_autoload
        }
        ConfiguredControls::Unreadable => {
            session.mark_unreadable(UnreadablePlugin::Configuration);
            false
        }
    };

    if !disables_autoload {
        session.load_entry_points();
    }
    for conftest in conftests {
        session.consider_module(*conftest);
    }
    session.register_legacy_tmpdir_plugin();
    if !conftests.contains(&request_file) {
        session.consider_module(request_file);
    }
    session.register_legacy_testdir_plugin();

    session.finish()
}

/// every plugin module installed in `program`'s environment: the core plugins and the
/// `pytest11` entry points, whatever a project's configuration blocks
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
pub(super) fn installed_plugins<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
) -> SessionPlugins<'db> {
    let mut session = Session::new(db, program);
    session.register_core_plugins();
    session.load_entry_points();
    session.register_legacy_tmpdir_plugin();
    session.register_legacy_testdir_plugin();
    session.finish()
}

/// the `conftest.py` files from `stop` down to `directory`, outermost first: pytest loads the
/// ones its configuration file's directory holds, and those below it, before it is configured.
/// with no configuration file where that stops depends on the invocation, so `stop` is `None`
/// and every ancestor's is taken
fn initial_conftests<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
    directory: &SystemPath,
    stop: Option<&SystemPath>,
) -> Vec<ProgramFile<'db>> {
    let mut conftests = Vec::new();
    for ancestor in directory.ancestors() {
        for extension in COLLECTED_EXTENSIONS {
            if let Ok(file) =
                system_path_to_file(db, ancestor.join(format!("conftest.{extension}")))
            {
                conftests.push(ProgramFile::new(db, file, program));
            }
        }
        if stop == Some(ancestor) {
            break;
        }
    }
    conftests.reverse();
    conftests
}

/// a `conftest.py` with `pytest_plugins` that a run of a directory above `directory` loads before
/// it is configured although it is in none of `directory`'s ancestors: pytest also tries the
/// `test*` directories of the one it is asked to run
fn initial_conftest_elsewhere(
    db: &dyn Db,
    request_file: ProgramFile<'_>,
    directory: &SystemPath,
    stop: Option<&SystemPath>,
) -> Option<Box<str>> {
    for ancestor in directory.ancestors() {
        for (name, file_type) in directory_listing(db, ancestor).ok()?.iter() {
            if !name.starts_with("test") || file_type.is_file() {
                continue;
            }
            for extension in COLLECTED_EXTENSIONS {
                let path = ancestor.join(name).join(format!("conftest.{extension}"));
                if directory.starts_with(ancestor.join(name)) {
                    continue;
                }
                if let Ok(file) = system_path_to_file(db, &path)
                    && binds_symbol(
                        db,
                        ProgramFile::new(db, file, request_file.program(db)),
                        "pytest_plugins",
                    )
                {
                    return Some(Box::from(path.as_str()));
                }
            }
        }
        if stop == Some(ancestor) {
            break;
        }
    }
    None
}

/// one plugin registration
struct Registration<'db> {
    name: Box<str>,
    scope: PluginScope<'db>,
    group: usize,
    /// whether the plugin is still registered. an unregistered one keeps its fixtures
    registered: bool,
}

/// a model of `PytestPluginManager` while a session registers its plugins
struct Session<'db> {
    db: &'db dyn Db,
    program: Program<'db>,
    registrations: Vec<Registration<'db>>,
    blocked: FxHashSet<Box<str>>,
    /// the group every registration joins while the entry points load, whose order is unknown
    entry_point_group: Option<usize>,
    next_group: usize,
    unreadable: Option<UnreadablePlugin>,
}

impl<'db> Session<'db> {
    fn new(db: &'db dyn Db, program: Program<'db>) -> Self {
        Self {
            db,
            program,
            registrations: Vec::new(),
            blocked: FxHashSet::default(),
            entry_point_group: None,
            next_group: 0,
            unreadable: None,
        }
    }

    fn mark_unreadable(&mut self, reason: UnreadablePlugin) {
        if self.unreadable.is_none() {
            tracing::debug!("pytest fixtures cannot be determined: {reason}");
            self.unreadable = Some(reason);
        }
    }

    fn is_registered(&self, name: &str) -> bool {
        self.registrations
            .iter()
            .any(|registration| registration.registered && &*registration.name == name)
    }

    /// registers a plugin that is not one of pytest's own
    fn register(&mut self, name: &str, scope: PluginScope<'db>) {
        self.add_registration(name, scope);
        match scope {
            // `PytestPluginManager.register` considers a module's own `pytest_plugins`
            PluginScope::Module(file) => self.consider_module(file),
            PluginScope::Class(class) => {
                let generates = class.iter_mro(self.db).any(|base| match base {
                    ClassBase::Dynamic(_) => true,
                    base => base
                        .into_class()
                        .and_then(|base| base.static_class_literal(self.db))
                        .is_some_and(|(base, _)| {
                            place_table(self.db, base.body_scope(self.db))
                                .symbol_by_name("pytest_generate_tests")
                                .is_some_and(Symbol::is_bound)
                        }),
                });
                if generates {
                    self.mark_unreadable(UnreadablePlugin::GeneratesArguments(name.into()));
                }
            }
        }
    }

    fn add_registration(&mut self, name: &str, scope: PluginScope<'db>) {
        let group = self.entry_point_group.unwrap_or_else(|| {
            self.next_group += 1;
            self.next_group
        });
        self.registrations.push(Registration {
            name: Box::from(name),
            scope,
            group,
            registered: true,
        });
    }

    /// `PytestPluginManager.consider_module`: imports the plugins `file`'s `pytest_plugins` names
    fn consider_module(&mut self, file: ProgramFile<'db>) {
        if binds_symbol(self.db, file, "pytest_generate_tests") {
            self.mark_unreadable(UnreadablePlugin::GeneratesArguments(self.describe(file)));
        }
        match module_plugin_names(self.db, file) {
            Some(names) => {
                for name in names {
                    self.import_plugin(name, true);
                }
            }
            None => {
                self.mark_unreadable(UnreadablePlugin::PluginsAttribute(self.describe(file)));
            }
        }
    }

    fn describe(&self, file: ProgramFile<'db>) -> Box<str> {
        file_to_module(self.db, file.resolver_file(self.db)).map_or_else(
            || Box::from(file.file(self.db).path(self.db).as_str()),
            |module| Box::from(module.name(self.db).as_str()),
        )
    }

    /// `PytestPluginManager.import_plugin`
    fn import_plugin(&mut self, name: &str, consider_entry_points: bool) {
        if self.blocked.contains(name) || self.is_registered(name) {
            return;
        }

        if consider_entry_points {
            let entry_points: Vec<_> =
                entry_point_index(self.db, self.program.resolver_environment(self.db))
                    .group(PYTEST_ENTRY_POINT_GROUP)
                    .iter()
                    .filter(|entry_point| &*entry_point.name == name)
                    .collect();
            if !entry_points.is_empty() {
                for entry_point in entry_points {
                    self.load_entry_point(entry_point);
                }
                return;
            }
        }

        let Some(builtin) = self.is_builtin_plugin(name) else {
            self.mark_unreadable(UnreadablePlugin::Name(name.into()));
            return;
        };
        let import_name = if builtin {
            format!("_pytest.{name}")
        } else {
            name.to_owned()
        };
        match self.resolve_module(&import_name) {
            Some(file) => self.register(name, PluginScope::Module(file)),
            None => self.mark_unreadable(UnreadablePlugin::Name(name.into())),
        }
    }

    /// whether `name` is one of `_pytest.config.builtin_plugins`, which pytest imports from the
    /// `_pytest` package. `None` when that cannot be read
    fn is_builtin_plugin(&self, name: &str) -> Option<bool> {
        let config = self.pytest_config_file()?;
        let builtin = builtin_plugin_names(self.db, config);
        if let Some(builtin) = builtin {
            return Some(builtin.iter().any(|builtin| &**builtin == name));
        }
        // every default plugin is a builtin one, so only a name outside them needs the set
        core_plugin_names(self.db, config)?
            .iter()
            .any(|core| &**core == name)
            .then_some(true)
    }

    fn pytest_config_file(&self) -> Option<ProgramFile<'db>> {
        let module = resolve_real_module_confident(
            self.db,
            self.program.resolver_environment(self.db),
            &KnownModule::PytestConfig.name(),
        )?;
        if !module.is_known(self.db, KnownModule::PytestConfig) {
            return None;
        }
        Some(self.program.program_file(self.db, module.file(self.db)?))
    }

    fn resolve_module(&self, name: &str) -> Option<ProgramFile<'db>> {
        let module = resolve_real_module_confident(
            self.db,
            self.program.resolver_environment(self.db),
            &ModuleName::new(name)?,
        )?;
        Some(self.program.program_file(self.db, module.file(self.db)?))
    }

    /// registers each core plugin, as `get_config` does before reading the configuration
    fn register_core_plugins(&mut self) {
        let Some(config) = self.pytest_config_file() else {
            self.mark_unreadable(UnreadablePlugin::CorePlugins);
            return;
        };
        let Some(names) = core_plugin_names(self.db, config) else {
            self.mark_unreadable(UnreadablePlugin::CorePlugins);
            return;
        };
        for name in names {
            if self.is_registered(name) {
                continue;
            }
            let import_name = if name.starts_with("_pytest.") {
                name.to_string()
            } else {
                format!("_pytest.{name}")
            };
            match self.resolve_module(&import_name) {
                // pytest's own `pytest_generate_tests` supplies what `parametrize` marks name
                Some(file) => self.add_registration(name, PluginScope::Module(file)),
                None => self.mark_unreadable(UnreadablePlugin::CorePlugin(name.clone())),
            }
        }
    }

    /// `PytestPluginManager.consider_pluginarg` for `-p no:<name>`
    fn block_argument(&mut self, name: &str) {
        // pytest removes the stepwise plugin along with the cache it depends on
        if name == "cacheprovider" {
            self.block("stepwise");
            self.block("pytest_stepwise");
        }
        self.block(name);
        if !name.starts_with("pytest_") {
            self.block(&format!("pytest_{name}"));
        }
    }

    /// `PytestPluginManager.consider_pluginarg` for `-p <name>`
    fn load_argument(&mut self, name: &str) {
        self.blocked.remove(name);
        if !name.starts_with("pytest_") {
            self.blocked.remove(format!("pytest_{name}").as_str());
        }
        self.import_plugin(name, true);
    }

    /// pluggy's `set_blocked`, which also unregisters a plugin already registered under `name`
    fn block(&mut self, name: &str) {
        for registration in &mut self.registrations {
            if &*registration.name == name {
                registration.registered = false;
            }
        }
        self.blocked.insert(Box::from(name));
    }

    /// pluggy's `load_setuptools_entrypoints("pytest11")`
    fn load_entry_points(&mut self) {
        self.next_group += 1;
        self.entry_point_group = Some(self.next_group);
        let entry_points = entry_point_index(self.db, self.program.resolver_environment(self.db))
            .group(PYTEST_ENTRY_POINT_GROUP);
        // an entry point is skipped when a plugin is already registered under its name. two
        // distributions can declare the same name, and which loads first is unknown, so every
        // one of them stays a candidate
        let mut names: FxHashMap<&str, bool> = FxHashMap::default();
        for entry_point in entry_points {
            let loads = *names.entry(&entry_point.name).or_insert_with(|| {
                !self.blocked.contains(&*entry_point.name) && !self.is_registered(&entry_point.name)
            });
            if loads {
                self.load_entry_point(entry_point);
            }
        }
        self.entry_point_group = None;
    }

    fn load_entry_point(&mut self, entry_point: &EntryPoint) {
        let scope = entry_point
            .object_reference()
            .and_then(|(module, attributes)| {
                let file = self.resolve_module(module)?;
                match attributes.as_slice() {
                    [] => Some(PluginScope::Module(file)),
                    [class] => {
                        let class = original_class_type(
                            self.db,
                            end_of_scope_definition(self.db, file, class)?,
                        )?;
                        Some(PluginScope::Class(class))
                    }
                    _ => None,
                }
            });
        match scope {
            Some(scope) => self.register(&entry_point.name, scope),
            None => self.mark_unreadable(UnreadablePlugin::EntryPoint(entry_point.name.clone())),
        }
    }

    /// `_pytest.legacypath.pytest_configure` registers its `LegacyTmpdirPlugin` when the
    /// `tmpdir` plugin is registered
    fn register_legacy_tmpdir_plugin(&mut self) {
        if self.is_registered("tmpdir") {
            self.register_legacy_plugin("legacypath-tmpdir", "LegacyTmpdirPlugin");
        }
    }

    /// `_pytest.legacypath.pytest_plugin_registered` registers its `LegacyTestdirPlugin` along
    /// with the `pytester` plugin
    fn register_legacy_testdir_plugin(&mut self) {
        if self.is_registered("pytester") {
            self.register_legacy_plugin("legacypath-pytester", "LegacyTestdirPlugin");
        }
    }

    fn register_legacy_plugin(&mut self, name: &str, class: &str) {
        if self.blocked.contains(name) {
            return;
        }
        let Some(PluginScope::Module(file)) = self
            .registrations
            .iter()
            .find(|registration| registration.registered && &*registration.name == "legacypath")
            .map(|registration| registration.scope)
        else {
            return;
        };
        match end_of_scope_definition(self.db, file, class)
            .and_then(|definition| original_class_type(self.db, definition))
        {
            Some(class) => self.add_registration(name, PluginScope::Class(class)),
            None => self.mark_unreadable(UnreadablePlugin::CorePlugin(name.into())),
        }
    }

    fn finish(self) -> SessionPlugins<'db> {
        // the groups go latest first, while the plugins within one keep the index's order
        let groups: Vec<Box<[PluginScope<'db>]>> = self
            .registrations
            .chunk_by(|first, second| first.group == second.group)
            .rev()
            .map(|group| {
                let mut scopes: Vec<PluginScope<'db>> = Vec::with_capacity(group.len());
                for registration in group {
                    if !scopes.contains(&registration.scope) {
                        scopes.push(registration.scope);
                    }
                }
                scopes.into_boxed_slice()
            })
            .collect();

        SessionPlugins {
            groups: groups.into_boxed_slice(),
            unreadable: self.unreadable,
        }
    }
}

/// the names of `_pytest.config.default_plugins`, in registration order
#[salsa::tracked(returns(as_deref), heap_size=ruff_memory_usage::heap_size)]
pub(super) fn core_plugin_names<'db>(
    db: &'db dyn Db,
    config_file: ProgramFile<'db>,
) -> Option<Box<[Box<str>]>> {
    let module = parsed_module(db, config_file.python_file(db)).load(db);
    let mut names = Vec::new();
    static_string_elements(db, config_file, &module, "default_plugins", &mut names, 0)?;
    Some(names.into_boxed_slice())
}

/// the names of `_pytest.config.builtin_plugins`, a set display such as
/// `{*default_plugins, "pytester"}`
#[salsa::tracked(returns(as_deref), heap_size=ruff_memory_usage::heap_size)]
fn builtin_plugin_names<'db>(
    db: &'db dyn Db,
    config_file: ProgramFile<'db>,
) -> Option<Box<[Box<str>]>> {
    let module = parsed_module(db, config_file.python_file(db)).load(db);
    let mut names = Vec::new();
    static_string_elements(db, config_file, &module, "builtin_plugins", &mut names, 0)?;
    Some(names.into_boxed_slice())
}

/// collects the strings of the module-level display bound to `name`
fn static_string_elements(
    db: &dyn Db,
    file: ProgramFile<'_>,
    module: &ParsedModuleRef,
    name: &str,
    names: &mut Vec<Box<str>>,
    depth: usize,
) -> Option<()> {
    // a display that reaches itself is not a static collection
    if depth > 16 {
        return None;
    }
    let definition = end_of_scope_definition(db, file, name)?;
    let expression = assigned_value(db, definition, module)?;
    collect_string_elements(db, file, module, expression, names, depth)
}

/// collects the strings of a display, following a `*name` or a bare name to another module-level
/// display
fn collect_string_elements(
    db: &dyn Db,
    file: ProgramFile<'_>,
    module: &ParsedModuleRef,
    expression: &ast::Expr,
    names: &mut Vec<Box<str>>,
    depth: usize,
) -> Option<()> {
    match expression {
        ast::Expr::Set(ast::ExprSet { elts, .. })
        | ast::Expr::List(ast::ExprList { elts, .. })
        | ast::Expr::Tuple(ast::ExprTuple { elts, .. }) => {
            elts.iter().try_for_each(|element| match element {
                ast::Expr::StringLiteral(literal) => {
                    names.push(Box::from(literal.value.to_str()));
                    Some(())
                }
                ast::Expr::Starred(starred) => {
                    collect_string_elements(db, file, module, &starred.value, names, depth)
                }
                _ => None,
            })
        }
        ast::Expr::Name(name) => {
            static_string_elements(db, file, module, name.id.as_str(), names, depth + 1)
        }
        ast::Expr::BinOp(binary) if binary.op == ast::Operator::Add => {
            collect_string_elements(db, file, module, &binary.left, names, depth)?;
            collect_string_elements(db, file, module, &binary.right, names, depth)
        }
        _ => None,
    }
}

/// the plugin names a module's `pytest_plugins` holds: empty when it binds no `pytest_plugins`,
/// and `None` when it is not a literal string or a display of them
///
/// `_get_plugin_specs_as_list` splits a string at its commas, without stripping the names. a list
/// anything else in the module refers to may have been changed since, so it is not static
#[salsa::tracked(returns(as_deref), heap_size=ruff_memory_usage::heap_size)]
fn module_plugin_names<'db>(db: &'db dyn Db, file: ProgramFile<'db>) -> Option<Box<[Box<str>]>> {
    let scope = global_scope(db, file);
    let table = place_table(db, scope);
    let Some(symbol) = table
        .symbol_id("pytest_plugins")
        .map(|symbol| table.symbol(symbol))
        .filter(|symbol| symbol.is_bound())
    else {
        return Some(Box::default());
    };

    let definition = end_of_scope_definition(db, file, "pytest_plugins")?;
    let module = parsed_module(db, file.python_file(db)).load(db);
    let elements = match assigned_value(db, definition, &module)? {
        ast::Expr::StringLiteral(literal) => {
            let specs = literal.value.to_str();
            return Some(if specs.is_empty() {
                Box::default()
            } else {
                specs.split(',').map(Box::from).collect()
            });
        }
        ast::Expr::Tuple(tuple) => &tuple.elts,
        ast::Expr::List(list) if !symbol.is_used() => &list.elts,
        _ => return None,
    };
    elements
        .iter()
        .map(|element| Some(Box::from(element.as_string_literal_expr()?.value.to_str())))
        .collect()
}

/// whether `file` binds `name` at module level
pub(super) fn binds_symbol(db: &dyn Db, file: ProgramFile<'_>, name: &str) -> bool {
    let table = place_table(db, global_scope(db, file));
    table
        .symbol_id(name)
        .is_some_and(|symbol| table.symbol(symbol).is_bound())
}

/// the value an assignment definition binds
pub(super) fn assigned_value<'ast>(
    db: &dyn Db,
    definition: Definition<'_>,
    module: &'ast ParsedModuleRef,
) -> Option<&'ast ast::Expr> {
    match definition.kind(db) {
        DefinitionKind::Assignment(assignment) => Some(assignment.value(module)),
        DefinitionKind::AnnotatedAssignment(assignment) => assignment.value(module),
        _ => None,
    }
}
