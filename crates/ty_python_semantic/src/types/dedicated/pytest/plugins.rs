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
//! pytest imports a plugin by its name, through `sys.path` as it is at that point: importing each
//! `conftest.py` and the test module puts the directory their packages start in on it, first in
//! the default `prepend` import mode (`_pytest.pathlib.import_path`), so a plugin can live beside
//! the `conftest.py` that names it
//!
//! a `-p <name>` names an entry point or a module. so does `pytest_plugins` from pytest 9.2, and
//! only a module before
//!
//! a module whose `pytest_plugins` is bound in branches registers the plugins of whichever binding
//! it ends with. the plugins of every binding form one group, as the entry points do, and a name
//! only some of them register leaves later registrations of it undetermined
//!
//! a `-p no:<name>` stops a plugin from registering under that name. one already registered, as
//! every core plugin is before `addopts` is read, is unregistered but keeps its fixtures: the
//! `pytest_plugin_registered` hook that collects them is historic, so the fixture manager, which
//! registers last, still receives it for every plugin there ever was
//!
//! `importlib.metadata` yields the entry points in the order the filesystem lists each search
//! path, which nothing records, so the entry-point plugins form one group rather than an order the
//! checker would have to guess. a fixture name two of them declare is undetermined, as which comes
//! last, and wins, is not known. of two entry points of one name pluggy loads only the first it
//! finds, so neither is certainly registered
//!
//! a plugin whose module does not resolve registers nothing, as pytest fails to import it. a plugin
//! the checker cannot read — an entry point whose object is not a module or class it can read, a
//! `pytest_plugins` that is not a static list of names, or a `pytest_generate_tests` hook that may
//! parametrize any name (see [`super::generated`]) — leaves the session's fixtures undetermined,
//! and [`SessionPlugins::unreadable`] says which. a hook that parametrizes only
//! names it spells leaves only those undetermined. what a hook writes through `metafunc.definition`
//! and `metafunc.config` is ignored by decision (see [`super::generated`])
//!
//! pytest-asyncio sets up the asynchronous fixtures it runs through its `pytest_fixture_setup`
//! hook, a wrapper that swaps the fixture's function for one that awaits it.
//! [`SessionPlugins::awaited_fixtures`] says which those are: they depend on its mode (see
//! [`AsyncioMode`]), and are known only while every plugin of the session can be read
//!
//! anyio's plugin, `anyio.pytest_plugin`, does the same for a coroutine or asynchronous generator
//! fixture when the test's fixture closure holds `anyio_backend`, and passes what it awaits from
//! the fixture, as pytest-asyncio would; otherwise it leaves the fixture alone. whichever of the
//! two hooks runs first, the test receives the awaited value, so anyio neither stops
//! pytest-asyncio's fixtures from being known nor changes what they provide. a fixture neither
//! awaits for a test is set up by pytest's own hook, which since pytest 9 fails the test rather
//! than pass it the coroutine or asynchronous generator the function returns
//!
//! any other implementation of `pytest_fixture_setup`, a plugin's or a `conftest.py`'s, a wrapper
//! or not, is not read. pytest passes the test the value its own implementation caches on the
//! fixture's definition, not the hook's result, so another implementation changes that value only
//! by writing the fixture's definition, which is pytest's own state and outside what the checker
//! reads

use ruff_db::files::{File, directory_entries_starting_with, system_path_to_file};
use ruff_db::parsed::{ParsedModuleRef, parsed_module};
use ruff_db::system::{SystemPath, SystemPathBuf};
use ruff_python_ast as ast;
use ruff_python_ast::name::Name;
use ruff_python_stdlib::identifiers::{is_identifier_continuation, is_identifier_start};
use ruff_text_size::{Ranged, TextRange};
use rustc_hash::{FxHashMap, FxHashSet};
use std::path::Component;
use ty_module_resolver::{
    DistributionName, EntryPoint, ImportingFile, KnownModule, ModuleName, SysPathAdditions,
    entry_point_index, file_to_module, installed_distribution_version, is_regular_package_at,
    resolve_module, resolve_real_module_confident, resolve_real_module_with_sys_path_additions,
};
use ty_python_core::definition::{Definition, DefinitionKind};
use ty_python_core::scope::{NodeWithScopeKind, ScopeId};
use ty_python_core::symbol::Symbol;
use ty_python_core::{
    Program, ProgramFile, global_scope, place_table, semantic_index, use_def_map,
};

use super::COLLECTED_EXTENSIONS;
use super::config::{
    AsyncioMode, AsyncioOptions, ConfiguredControls, ConftestCut, IdOptions, ImportMode,
    IssuedWarning, MarkerOptions, PluginArgument, PytestConfiguration, project_root,
    pytest_configurations,
};
use super::fixtures::{end_of_scope_definition, installed_pytest_version, is_unresolved_import};
use super::generated::{GENERATE_TESTS_HOOK, GeneratedArguments, module_generated_arguments};
use super::marks::MarkArguments;
use crate::Db;
use crate::place::definitions::{DefinitionResolution, definitions_for_module_global};
use crate::types::infer::original_class_type;
use crate::types::{
    ClassBase, ClassLiteral, ProgramEnvironment, Type, binding_type, may_exist_at_runtime,
};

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
    groups: Box<[PluginGroup<'db>]>,
    /// the plugins of an entry point that shares its name with another, of which only the one
    /// found first loads (see [`Provenance::SharedEntryPointName`])
    may_not_load: Box<[PluginScope<'db>]>,
    /// the first plugin the session may register that the checker cannot read
    unreadable: Option<UnreadablePlugin>,
    /// the first plugin the session may register that cannot be read for more than the arguments
    /// its `pytest_generate_tests` hook may supply, which may then do anything as pytest collects
    unread_plugin: Option<UnreadablePlugin>,
    /// the names the `pytest_generate_tests` hooks of the session's modules may parametrize
    /// directly, which need no fixture
    generated: Box<[Name]>,
    awaited_fixtures: AwaitedFixtures,
    item_hooks: ItemHooks,
    /// the `conftest.py` files the session loads from the request file's directory up, nearest
    /// first
    conftests: Box<[ProgramFile<'db>]>,
    /// whether the session certainly loads each of `conftests`
    conftest_loading: ConftestLoading,
    /// the plugins every run of the session registers before it imports the request file, but the
    /// `conftest.py` files (see [`SessionPlugins::registered_before_import`])
    before_import: Box<[PluginScope<'db>]>,
    /// the plugins every run of the session registers as the request file's own `pytest_plugins`
    /// names them, as it imports the file, that it has not registered before
    at_import: Box<[PluginScope<'db>]>,
    /// the plugins registered for a `pytest_plugins` the checker cannot tell pytest reads, with
    /// the module and the range of its first binding (see [`pytest_plugins_unsure_at`])
    unsure_listings: Box<[UnsureListing<'db>]>,
    /// the names the configuration's `usefixtures` option gives, which every test uses, or `None`
    /// when they are not known
    usefixtures: Option<Box<[Name]>>,
    /// whether a plugin other than pytest's own may parametrize a test or give its cases ids:
    /// it implements `pytest_generate_tests` or `pytest_make_parametrize_id`, other than the
    /// `pytest_generate_tests` of pytest-asyncio that `asyncio_cases` describes
    case_hooks: bool,
    /// which tests pytest-asyncio's `pytest_generate_tests` may parametrize
    asyncio_cases: AsyncioCases,
    /// pytest-asyncio's plugin, where `asyncio_cases` describes its `pytest_generate_tests`
    asyncio_hook: Option<PluginScope<'db>>,
    /// whether a plugin other than pytest's own implements `pytest_asyncio_loop_factories`
    loop_factories: bool,
    /// who calls the session's tests: see [`SessionPlugins::calls_tests`]
    test_caller: TestCaller,
    asyncio_stops: AsyncioStops,
    /// the options of the configuration that decide the ids of a parametrized test's cases,
    /// `None` when the configuration cannot be read
    ids: Option<IdOptions>,
    /// whether only a pytest older than 9.0 runs the session, under configuration it finds past
    /// native toml configuration
    before_pytest_9: bool,
    /// what the configuration says of the marks pytest refuses, `None` when it cannot be read
    marks: Option<ConfiguredMarks>,
}

/// a plugin registered for a `pytest_plugins` the checker cannot tell pytest reads, which may not
/// be registered on every run (see [`SessionPlugins::unsure_listings`])
#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct UnsureListing<'db> {
    pub(super) plugin: PluginScope<'db>,
    /// the module that binds the `pytest_plugins`
    pub(super) file: ProgramFile<'db>,
    /// where it first binds it
    pub(super) range: TextRange,
}

/// plugins a session registers together: the entry points, or the plugins of the bindings of a
/// module's `pytest_plugins` it may end with
#[derive(Debug, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct PluginGroup<'db> {
    plugins: Box<[PluginScope<'db>]>,
    /// whether they are the plugins of the `pytest11` entry points, which pytest registers in the
    /// order `importlib.metadata` finds the installed distributions, which nothing records
    entry_points: bool,
}

impl<'db> PluginGroup<'db> {
    pub(super) fn plugins(&self) -> &[PluginScope<'db>] {
        &self.plugins
    }

    /// whether pytest registers the group's plugins in an order nothing records, so that which
    /// of two fixtures of one name the group's plugins declare comes last, and wins, is not known
    pub(super) fn is_unordered(&self) -> bool {
        self.entry_points
    }
}

/// what a session's configuration says of the marks pytest refuses as a test module is imported
#[derive(Debug, Clone, Default, Eq, PartialEq, get_size2::GetSize)]
pub(super) struct ConfiguredMarks {
    /// the configuration file, which the lines of its `markers` are written in
    pub(super) file: Option<File>,
    pub(super) options: MarkerOptions,
}

/// what the `pytest_pycollect_makeitem` hooks of a session's plugins may do to the fixtures a test
/// uses, before pytest computes them
///
/// pytest's own hook makes the test's item. a hook of another plugin runs first, and may give the
/// function marks or make the item itself. anyio's has a coroutine test use `anyio_backend`, through
/// a `usefixtures` mark, in its auto mode or when the test has an `anyio` mark
///
/// pytest-asyncio's is a hook wrapper around the others. each item they make for a coroutine or an
/// asynchronous generator function that has an `asyncio` mark, which its auto mode gives every
/// such test, it replaces with one of its own that keeps the item's fixtures, so it makes no item
/// of its own. the item of an asynchronous generator function gets an `xfail(run=False)` mark,
/// which has pytest not run the test, nor set its fixtures up
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, get_size2::GetSize)]
pub(super) struct ItemHooks {
    /// anyio's plugin is registered
    pub(super) anyio: bool,
    /// which tests pytest-asyncio's plugin may replace the items of, as far as its mode says
    pub(super) asyncio: AsyncioItems,
    /// a plugin other than pytest's own, anyio's and pytest-asyncio's implements the hook
    pub(super) other: bool,
}

/// who calls a session's tests through `pytest_pyfunc_call`
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, get_size2::GetSize)]
enum TestCaller {
    /// pytest's own implementation, or one that passes the test the arguments pytest set up
    #[default]
    Pytest,
    /// a plugin's implementation that is not a wrapper, which may pass the test anything
    Plugin,
}

/// which tests pytest-asyncio's `pytest_pycollect_makeitem` hook wrapper may replace the items of
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, PartialOrd, Ord, get_size2::GetSize)]
pub(super) enum AsyncioItems {
    /// none: the plugin is not registered
    #[default]
    None,
    /// those that have an `asyncio` mark, in its strict mode
    Marked,
    /// every coroutine or asynchronous generator test, in its auto mode or a mode that is not known
    All,
}

/// which tests pytest-asyncio's `pytest_generate_tests` hook reads the `asyncio` mark of, and may
/// parametrize
///
/// in pytest-asyncio 1.4 and 1.5 the hook returns at once for a test that is not a coroutine or an
/// asynchronous generator function, and for one without an `asyncio` mark, which its auto mode
/// gives every such test. it then reads the test's nearest `asyncio` mark, failing the collector of
/// the test for one it refuses (see `_parse_asyncio_marker`), and parametrizes the test by the loop
/// factories the `pytest_asyncio_loop_factories` hooks serving it give, only when such a hook is
/// implemented. a test whose collector may fail lists no cases, nor does any other test of its
/// module, as the collector may be the module's. the hook of an earlier version works otherwise,
/// and one of a later version is not known, so either is a hook that may parametrize any test
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, get_size2::GetSize)]
pub(super) enum AsyncioCases {
    /// none: the plugin is not registered, or does not implement the hook
    #[default]
    None,
    /// those that have an `asyncio` mark, in its strict mode
    Marked,
    /// every coroutine or asynchronous generator test, in its auto mode
    All,
}

/// whether pytest-asyncio's `pytest_generate_tests` hook, as [`AsyncioCases`] describes it, accepts
/// an `asyncio` mark given `arguments` while no `pytest_asyncio_loop_factories` hook is
/// implemented: it fails the collection of the test's module for a positional argument, a keyword
/// other than `loop_scope`, `scope` and `loop_factories`, a scope that is not one, or any
/// `loop_factories` (`_parse_asyncio_marker`). `scope` it warns of as deprecated, and a warnings
/// filter may make that warning an error
pub(super) fn asyncio_accepts_mark(arguments: &MarkArguments<'_, '_>) -> bool {
    !arguments.is_unreadable()
        && arguments.positional().is_empty()
        && arguments.keyword_names().all(|name| name == "loop_scope")
        && match arguments.keyword("loop_scope") {
            None | Some((_, ast::Expr::NoneLiteral(_))) => true,
            Some((_, ast::Expr::StringLiteral(scope))) => matches!(
                scope.value.to_str(),
                "function" | "class" | "module" | "package" | "session"
            ),
            Some(_) => false,
        }
}

/// what of pytest-asyncio 1.4 and 1.5 may stop pytest collecting tests in a session, beyond the
/// `asyncio` marks their `pytest_generate_tests` refuses
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, get_size2::GetSize)]
struct AsyncioStops {
    /// its `pytest_configure` may abort the session, which then collects nothing (see
    /// [`AsyncioOptions::may_abort_configure`])
    configure: bool,
    /// the warning filters may make an error of the warning it issues while it collects an
    /// asynchronous generator test it runs, which fails the test's collector (see
    /// [`ASYNC_GENERATOR_WARNING`])
    generator_warning: bool,
}

/// whether a session certainly loads each of the `conftest.py` files it finds
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, get_size2::GetSize)]
enum ConftestLoading {
    /// every run of the session loads each of them
    Certain,
    /// a relative `--confcutdir` leaves which of them a run loads to the directory pytest is run
    /// from (see [`ConftestBound::Invocation`])
    #[default]
    DependsOnInvocation,
}

/// which asynchronous fixtures the plugins of a session run, which they await
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, get_size2::GetSize)]
pub(super) enum AwaitedFixtures {
    /// the plugins that may set an asynchronous fixture up are pytest-asyncio's and anyio's,
    /// which pass what they await from it, and pytest's own
    Known {
        /// the fixtures one of them awaits for every test that uses them: pytest-asyncio's, as
        /// its mode says, where it is certainly registered
        always: AwaitedKinds,
        /// the fixtures one of them may await for some test: those pytest-asyncio may await, and
        /// with anyio's plugin registered every one, which it awaits for a test whose fixtures
        /// hold `anyio_backend`
        sometimes: AwaitedKinds,
    },
    /// a plugin the checker cannot read may be registered, so which plugins await a fixture is not
    /// known
    #[default]
    Unknown,
}

/// which asynchronous fixtures a plugin awaits
#[derive(Clone, Copy, Debug, Eq, PartialEq, get_size2::GetSize)]
pub(super) enum AwaitedKinds {
    None,
    /// those `pytest_asyncio.fixture` declares
    Declared,
    /// every fixture whose function is a coroutine function or an asynchronous generator function
    All,
}

impl AwaitedKinds {
    /// whether these include a fixture that `pytest_asyncio.fixture` declares when `for_asyncio`
    pub(super) fn includes(self, for_asyncio: bool) -> bool {
        match self {
            AwaitedKinds::None => false,
            AwaitedKinds::Declared => for_asyncio,
            AwaitedKinds::All => true,
        }
    }
}

impl<'db> SessionPlugins<'db> {
    /// whether a `pytest_generate_tests` hook of the session may supply `name` without a fixture
    pub(super) fn generates(&self, name: &Name) -> bool {
        self.generated.contains(name)
    }

    /// the plugins in groups, latest registration first
    pub(super) fn groups(&self) -> impl Iterator<Item = &[PluginScope<'db>]> {
        self.groups.iter().map(PluginGroup::plugins)
    }

    /// the groups of plugins, latest registration first
    pub(super) fn plugin_groups(&self) -> &[PluginGroup<'db>] {
        &self.groups
    }

    /// the plugins every run of the session has registered before it imports the request file: the
    /// `conftest.py` files it loads, where it certainly loads each, and the plugins registered
    /// otherwise but by the request file's own `pytest_plugins`, pytest's own among them. a plugin
    /// only some bindings of a `pytest_plugins` register is not among them, nor one of an entry
    /// point whose name another shares
    pub(super) fn registered_before_import(&self) -> impl Iterator<Item = PluginScope<'db>> + '_ {
        let conftests: &[ProgramFile<'db>] = match self.conftest_loading {
            ConftestLoading::Certain => &self.conftests,
            ConftestLoading::DependsOnInvocation => &[],
        };
        conftests
            .iter()
            .map(|conftest| PluginScope::Module(*conftest))
            .chain(self.before_import.iter().copied())
    }

    /// the plugins every run of the session registers as it imports the request file, which its
    /// own `pytest_plugins` names, that are not among [`Self::registered_before_import`]
    pub(super) fn registered_at_import(&self) -> impl Iterator<Item = PluginScope<'db>> + '_ {
        self.at_import.iter().copied()
    }

    /// the plugins the session registers for a `pytest_plugins` the checker cannot tell pytest
    /// reads, each with the module that binds it and where it first does, which a plugin among
    /// [`Self::registered_before_import`] and [`Self::registered_at_import`] is registered
    /// otherwise too
    pub(super) fn unsure_listings(&self) -> impl Iterator<Item = UnsureListing<'db>> + '_ {
        self.unsure_listings.iter().copied()
    }

    /// whether `plugin` may not be registered though it is listed: it is the plugin of an entry
    /// point that shares its name with another, of which only the one found first loads, or a
    /// plugin such an entry point names
    pub(super) fn may_not_load(&self, plugin: PluginScope<'db>) -> bool {
        self.may_not_load.contains(&plugin)
    }

    /// why some fixture of the session cannot be known, if one cannot
    pub(super) fn unreadable(&self) -> Option<&UnreadablePlugin> {
        self.unreadable.as_ref()
    }

    /// whether a plugin the session may register cannot be read for more than the arguments its
    /// `pytest_generate_tests` hook may supply, whose effects on the marks of a test are read from
    /// the hook itself
    pub(super) fn plugins_unread(&self) -> bool {
        self.unread_plugin.is_some()
    }

    /// which asynchronous fixtures the session's plugins run and await, as far as they say
    pub(super) fn awaited_fixtures(&self) -> AwaitedFixtures {
        self.awaited_fixtures
    }

    /// what the `pytest_pycollect_makeitem` hooks of the session's plugins may do to the fixtures a
    /// test uses. a `conftest.py` may implement the hook too
    pub(super) fn item_hooks(&self) -> ItemHooks {
        self.item_hooks
    }

    /// the `conftest.py` files the session loads from the request file's directory up, nearest
    /// first. pytest loads none above the directory of its configuration file
    pub(super) fn conftests(&self) -> &[ProgramFile<'db>] {
        &self.conftests
    }

    /// whether the session certainly loads each of [`Self::conftests`], rather than only some runs
    /// of it
    pub(super) fn loads_conftests_certainly(&self) -> bool {
        matches!(self.conftest_loading, ConftestLoading::Certain)
    }

    /// the names of the fixtures the configuration's `usefixtures` option has every test use, as
    /// the autouse fixtures of the session's root node (`FixtureManager._nodeid_autousenames`), or
    /// `None` when they are not known
    pub(super) fn usefixtures(&self) -> Option<&[Name]> {
        self.usefixtures.as_deref()
    }

    /// whether a plugin other than pytest's own may parametrize a test or give its cases ids,
    /// other than as [`Self::asyncio_cases`] says pytest-asyncio's hook does. a `conftest.py` may
    /// too
    pub(super) fn has_case_hooks(&self) -> bool {
        self.case_hooks
    }

    /// which tests pytest-asyncio's `pytest_generate_tests` hook may parametrize
    pub(super) fn asyncio_cases(&self) -> AsyncioCases {
        self.asyncio_cases
    }

    /// whether `scope` is pytest-asyncio's plugin and [`AsyncioCases`] describes its
    /// `pytest_generate_tests` hook. the hook reads the marks of `metafunc.definition`, and in its
    /// auto mode gives a coroutine or asynchronous generator test an `asyncio` mark, but changes
    /// none of the test's `parametrize` marks
    pub(super) fn is_read_asyncio_hook(&self, scope: PluginScope<'db>) -> bool {
        self.asyncio_hook == Some(scope)
    }

    /// whether a plugin other than pytest's own implements `pytest_asyncio_loop_factories`, through
    /// which pytest-asyncio parametrizes a test. a `conftest.py` may too
    pub(super) fn has_loop_factories(&self) -> bool {
        self.loop_factories
    }

    /// whether a plugin other than pytest's own, anyio's and pytest-asyncio's implements
    /// `pytest_pyfunc_call` other than as a wrapper (see [`implements_non_wrapper_hook`]): such an
    /// implementation calls the test in pytest's place, with whatever arguments it gives it.
    /// anyio's and pytest-asyncio's pass the test the arguments pytest set up. a `conftest.py` may
    /// too
    pub(super) fn calls_tests(&self) -> bool {
        self.test_caller == TestCaller::Plugin
    }

    /// whether pytest-asyncio's `pytest_configure` may abort the session, which then collects
    /// nothing
    pub(super) fn asyncio_aborts(&self) -> bool {
        self.asyncio_stops.configure
    }

    /// whether the warning filters may make an error of the warning pytest-asyncio issues while it
    /// collects an asynchronous generator test it runs, which fails the test's collector
    pub(super) fn asyncio_generator_warning_raises(&self) -> bool {
        self.asyncio_stops.generator_warning
    }

    /// the options of the configuration that decide the ids of a parametrized test's cases, `None`
    /// when the configuration cannot be read
    pub(super) fn id_options(&self) -> Option<&IdOptions> {
        self.ids.as_ref()
    }

    /// whether only a pytest older than 9.0 runs the session
    pub(super) fn is_before_pytest_9(&self) -> bool {
        self.before_pytest_9
    }

    /// what the configuration says of the marks pytest refuses, `None` when it cannot be read
    pub(super) fn marks(&self) -> Option<&ConfiguredMarks> {
        self.marks.as_ref()
    }

    /// the module of every registered plugin
    pub(super) fn files(&self, db: &'db dyn Db) -> impl Iterator<Item = ProgramFile<'db>> {
        self.groups().flatten().map(move |scope| scope.file(db))
    }
}

impl<'db> PluginScope<'db> {
    /// the module the plugin is, or defines it
    fn file(self, db: &'db dyn Db) -> ProgramFile<'db> {
        match self {
            PluginScope::Module(file) => file,
            PluginScope::Class(class) => class.program_file(db),
        }
    }
}

/// a plugin the session may register whose fixtures the checker cannot read
#[derive(Debug, Clone, Eq, PartialEq, get_size2::GetSize)]
pub(super) enum UnreadablePlugin {
    /// the configuration file holds pytest configuration the checker cannot read
    Configuration,
    /// `_pytest.config.default_plugins` is not a static list of names
    CorePlugins,
    /// a plugin of pytest's own registers whose class cannot be read
    CorePlugin(Box<str>),
    /// a plugin named by `-p` or `pytest_plugins` that may or may not be one of pytest's own, as
    /// `_pytest.config.builtin_plugins` cannot be read
    Name(Box<str>),
    /// a name in a module's `pytest_plugins` that is an entry point's, which only pytest 9.2 and
    /// later look up there, where the installed version is not known or is a pre-release of 9.2
    EntryPointOrModule(Box<str>),
    /// a `pytest11` entry point whose object, in a module that resolves, is not a module or class
    /// that can be read
    EntryPoint(Box<str>),
    /// a module whose `pytest_plugins` is not a static list of names
    PluginsAttribute(Box<str>),
    /// a module with a `pytest_generate_tests` hook that may parametrize any name
    GeneratesArguments(Box<str>),
    /// a `conftest.py` that some runs load, and that names plugins
    ConftestElsewhere(Box<str>),
    /// a plugin only some bindings of a module's `pytest_plugins` register, which a later module
    /// names again: where it is not registered yet, it is registered there
    ConditionalPlugin(Box<str>),
}

impl std::fmt::Display for UnreadablePlugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Configuration => f.write_str("the pytest configuration file cannot be read"),
            Self::CorePlugins => f.write_str("pytest's `default_plugins` is not static"),
            Self::CorePlugin(name) => write!(f, "the core plugin `{name}` cannot be read"),
            Self::Name(name) => write!(
                f,
                "whether the plugin `{name}` is pytest's own is not known"
            ),
            Self::EntryPointOrModule(name) => write!(
                f,
                "whether the plugin `{name}` is an entry point or a module is not known"
            ),
            Self::EntryPoint(name) => {
                write!(f, "the `pytest11` entry point `{name}` cannot be read")
            }
            Self::PluginsAttribute(module) => {
                write!(
                    f,
                    "`{module}.pytest_plugins` is not a static list of plugin names"
                )
            }
            Self::ConftestElsewhere(path) => write!(f, "`{path}` is loaded by some runs only"),
            Self::ConditionalPlugin(name) => {
                write!(f, "the plugin `{name}` is registered by some bindings only")
            }
            Self::GeneratesArguments(module) => {
                write!(
                    f,
                    "`{module}.pytest_generate_tests` may parametrize any name"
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
    let _home = super::project::HomeComputation::enter("pytest::plugins::session_plugins");
    // a file with no directory, such as an unsaved one, has neither configuration nor conftests
    let Some(directory) = request_file
        .file(db)
        .path(db)
        .as_system_path()
        .and_then(SystemPath::parent)
    else {
        return Box::new([session(
            db,
            request_file,
            &PytestConfiguration::default(),
            &[],
            &ConftestBound::Below(None),
        )]);
    };

    pytest_configurations(
        db,
        directory,
        project_root(db, request_file.program(db), directory),
    )
    .iter()
    .map(|configuration| {
        let stop = configuration.directory.as_deref();
        let bound = ConftestBound::of(configuration);
        let conftests = initial_conftests(db, request_file.program(db), directory, &bound);
        let mut session = session(db, request_file, configuration, &conftests, &bound);
        if let Some(conftest) =
            initial_conftest_elsewhere(db, request_file, directory, stop, &bound)
        {
            if session.unread_plugin.is_none() {
                session.unread_plugin = Some(UnreadablePlugin::ConftestElsewhere(conftest.clone()));
            }
            if session.unreadable.is_none() {
                session.unreadable = Some(UnreadablePlugin::ConftestElsewhere(conftest));
            }
        }
        session.conftests = conftests.into_iter().rev().collect();
        if matches!(bound, ConftestBound::Invocation) {
            session.conftest_loading = ConftestLoading::DependsOnInvocation;
        }
        session
    })
    .collect()
}

/// which of the `conftest.py` files in the directories of a module and above it a session loads
/// (`PytestPluginManager._loadconftestmodules`): every one, unless `--noconftest` is given, but
/// one in a directory above the `--confcutdir`, which defaults to the configuration file's
/// directory (`Config._preparse`)
enum ConftestBound {
    /// none, as `--noconftest` says
    None,
    /// those in any directory but the ones above this, or every one where it is `None`, as there
    /// is no configuration file. its directory then depends on the invocation, and every ancestor's
    /// is taken
    Below(Option<SystemPathBuf>),
    /// which depends on the directory pytest is run from: pytest resolves a relative `--confcutdir`
    /// against it, and refuses a run from one where it names no directory
    Invocation,
}

impl ConftestBound {
    fn of(configuration: &PytestConfiguration<'_>) -> Self {
        let default = || ConftestBound::Below(configuration.directory.clone());
        let ConfiguredControls::Read(controls) = &configuration.controls else {
            return default();
        };
        if controls.noconftest {
            return ConftestBound::None;
        }
        match &controls.confcutdir {
            None => default(),
            Some(ConftestCut::Directory(directory))
                if names_one_directory(
                    SystemPath::new(&**directory),
                    configuration.directory.as_deref(),
                ) =>
            {
                // `absolutepath` normalises the path as `os.path.abspath` does
                ConftestBound::Below(Some(SystemPath::absolute(&**directory, "/")))
            }
            // a `--confcutdir` given no value has pytest refuse every run, which then runs nothing,
            // so what it would load is moot
            Some(ConftestCut::Directory(_) | ConftestCut::Missing) => ConftestBound::Invocation,
        }
    }

    /// whether the session may load a `conftest.py` in `directory`: pytest skips one only in a
    /// directory above the `--confcutdir`, whichever directory that is (`_is_in_confcutdir`)
    fn admits(&self, directory: &SystemPath) -> bool {
        match self {
            ConftestBound::None => false,
            ConftestBound::Below(None) | ConftestBound::Invocation => true,
            ConftestBound::Below(Some(cut)) => {
                !(cut.starts_with(directory) && cut.as_path() != directory)
            }
        }
    }
}

/// whether `path` names one directory whatever directory pytest is run from, as an absolute path
/// does. a windows path with a root and no drive, `\src\tests`, is on the drive pytest is run from,
/// which a file system whose paths have no drive, as the configuration's then has none, leaves
/// to just one
fn names_one_directory(path: &SystemPath, configuration: Option<&SystemPath>) -> bool {
    path.is_absolute()
        || (path.as_utf8_path().has_root()
            && configuration.is_some_and(|configuration| {
                !matches!(
                    configuration.as_std_path().components().next(),
                    Some(Component::Prefix(_))
                )
            }))
}

/// the session that runs `request_file` under one configuration
fn session<'db>(
    db: &'db dyn Db,
    request_file: ProgramFile<'db>,
    configuration: &PytestConfiguration<'db>,
    conftests: &[ProgramFile<'db>],
    bound: &ConftestBound,
) -> SessionPlugins<'db> {
    let mut session = Session::new(db, request_file.program(db));
    session.register_core_plugins();

    let disables_autoload = match &configuration.controls {
        ConfiguredControls::Default => false,
        ConfiguredControls::Read(controls) => {
            match controls.import_mode {
                Some(import_mode) => session.import_mode = import_mode,
                None => session.mark_unreadable(UnreadablePlugin::Configuration),
            }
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
        session.import_path(*conftest);
        // the plugins of a `conftest.py` only some runs load are registered by those runs alone
        if matches!(bound, ConftestBound::Invocation)
            && binds_symbol(db, *conftest, "pytest_plugins")
        {
            session.mark_unreadable(UnreadablePlugin::ConftestElsewhere(Box::from(
                conftest.file(db).path(db).as_str(),
            )));
        } else {
            session.consider_module(*conftest);
        }
    }
    session.register_legacy_tmpdir_plugin();
    if !conftests.contains(&request_file) {
        session.import_path(request_file);
        session.importing_request = true;
        session.consider_module(request_file);
        session.importing_request = false;
    }
    session.register_legacy_testdir_plugin();

    let mut plugins = session.finish(configuration.asyncio_mode.mode());
    plugins.before_pytest_9 = configuration.before_pytest_9;
    plugins.marks = match (&configuration.controls, configuration.options) {
        (_, Some(options)) => Some(ConfiguredMarks {
            file: configuration.file,
            options: options.markers.clone(),
        }),
        (ConfiguredControls::Unreadable, None) => None,
        (_, None) => Some(ConfiguredMarks::default()),
    };
    plugins.ids = match (&configuration.controls, configuration.options) {
        (_, Some(options)) => Some(options.ids.clone()),
        (ConfiguredControls::Unreadable, None) => None,
        (_, None) => Some(IdOptions::default()),
    };
    plugins.usefixtures = match configuration.options {
        Some(options) => options
            .usefixtures
            .values(&[])
            .map(|names| names.into_iter().map(Name::new).collect()),
        None => Some(Box::default()),
    };
    if plugins.asyncio_cases != AsyncioCases::None
        && let Some(release) = installed_loop_factory_release(db, request_file.program(db))
    {
        let default = AsyncioOptions::default();
        let options = configuration
            .options
            .map_or(&default, |options| &options.asyncio);
        plugins.asyncio_stops = AsyncioStops {
            configure: options
                .may_abort_configure(release.fixture_scopes(), &release.unset_scope_warning()),
            generator_warning: options.filters.may_raise(&ASYNC_GENERATOR_WARNING),
        };
    }
    plugins
}

/// every plugin module installed in `program`'s environment: the core plugins and the
/// `pytest11` entry points, whatever a project's configuration blocks
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
pub(super) fn installed_plugins<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
) -> SessionPlugins<'db> {
    let _home = super::project::HomeComputation::enter("pytest::plugins::installed_plugins");
    let mut session = Session::new(db, program);
    session.register_core_plugins();
    session.load_entry_points();
    session.register_legacy_tmpdir_plugin();
    session.register_legacy_testdir_plugin();
    // only the plugins are asked of it, not what they do
    session.finish(AsyncioMode::Unknown)
}

/// the `conftest.py` files of `directory` and its ancestors that `bound` admits, outermost first:
/// pytest loads them before it is configured, when it is asked to run a path in `directory`
fn initial_conftests<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
    directory: &SystemPath,
    bound: &ConftestBound,
) -> Vec<ProgramFile<'db>> {
    let mut conftests = Vec::new();
    for ancestor in directory.ancestors() {
        if !bound.admits(ancestor) {
            continue;
        }
        for extension in COLLECTED_EXTENSIONS {
            if let Ok(file) =
                system_path_to_file(db, ancestor.join(format!("conftest.{extension}")))
            {
                conftests.push(ProgramFile::new(db, file, program));
            }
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
    bound: &ConftestBound,
) -> Option<Box<str>> {
    for ancestor in directory.ancestors() {
        // only the `test*` entries are read, so that what else is made in a directory above the
        // project leaves what is found here as it was
        for (name, file_type) in directory_entries_starting_with(db, ancestor, "test").ok()? {
            if file_type.is_file() || !bound.admits(&ancestor.join(name)) {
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
    /// whether only some bindings of a module's `pytest_plugins` register it
    conditional: bool,
    provenance: Provenance,
    /// whether the request file's own `pytest_plugins` registers it, as the file is imported
    at_import: bool,
    /// the module and the first binding of the `pytest_plugins` the checker cannot tell pytest
    /// reads that registers it, where one does (see [`pytest_plugins_unsure_at`])
    unsure_at: Option<(ProgramFile<'db>, TextRange)>,
}

/// where a registration comes from, as far as it decides what the plugin may do
#[derive(Clone, Copy, Eq, PartialEq)]
enum Provenance {
    /// pytest's own plugins
    Core,
    /// the entry point of a name another one shares, of which only the first found loads, or a
    /// plugin such an entry point names
    SharedEntryPointName,
    Other,
}

/// what names a plugin pytest imports by name
#[derive(Clone, Copy, Eq, PartialEq)]
enum NamedBy {
    /// `-p <name>` in the arguments
    Argument,
    /// the `pytest_plugins` of a module
    Module,
}

/// a model of `PytestPluginManager` while a session registers its plugins
struct Session<'db> {
    db: &'db dyn Db,
    program: Program<'db>,
    registrations: Vec<Registration<'db>>,
    blocked: FxHashSet<Box<str>>,
    /// the group every registration joins while registrations happen in an order that is
    /// unknown: while the entry points load, or the plugins of a module's `pytest_plugins` bound
    /// in branches
    shared_group: Option<usize>,
    /// whether registrations happen for only some bindings of a module's `pytest_plugins`
    conditional: bool,
    /// where the registrations happening come from
    registering: Provenance,
    /// whether the registrations happening are those of the request file's own `pytest_plugins`
    importing_request: bool,
    /// the module and the first binding of the `pytest_plugins` the checker cannot tell pytest
    /// reads that the registrations happening are made for, where they are
    unsure_listing: Option<(ProgramFile<'db>, TextRange)>,
    next_group: usize,
    /// the groups of entry points, registered in an order nothing records
    entry_point_groups: FxHashSet<usize>,
    unreadable: Option<UnreadablePlugin>,
    unread_plugin: Option<UnreadablePlugin>,
    generated: Vec<Name>,
    import_mode: ImportMode,
    /// the directories importing a `conftest.py` or the test module has put on `sys.path` ahead
    /// of the environment's own, the first searched first
    sys_path_front: Vec<SystemPathBuf>,
    /// those it has put after them
    sys_path_back: Vec<SystemPathBuf>,
}

impl<'db> Session<'db> {
    fn new(db: &'db dyn Db, program: Program<'db>) -> Self {
        Self {
            db,
            program,
            registrations: Vec::new(),
            blocked: FxHashSet::default(),
            shared_group: None,
            conditional: false,
            registering: Provenance::Other,
            importing_request: false,
            unsure_listing: None,
            next_group: 0,
            entry_point_groups: FxHashSet::default(),
            unreadable: None,
            unread_plugin: None,
            generated: Vec::new(),
            import_mode: ImportMode::Prepend,
            sys_path_front: Vec::new(),
            sys_path_back: Vec::new(),
        }
    }

    fn mark_unreadable(&mut self, reason: UnreadablePlugin) {
        if self.unread_plugin.is_none()
            && !matches!(reason, UnreadablePlugin::GeneratesArguments(_))
        {
            self.unread_plugin = Some(reason.clone());
        }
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
            PluginScope::Class(_) => {
                if implements_hook(self.db, scope, GENERATE_TESTS_HOOK) {
                    self.mark_unreadable(UnreadablePlugin::GeneratesArguments(name.into()));
                }
            }
        }
    }

    fn add_registration(&mut self, name: &str, scope: PluginScope<'db>) {
        let group = self.shared_group.unwrap_or_else(|| {
            self.next_group += 1;
            self.next_group
        });
        self.registrations.push(Registration {
            name: Box::from(name),
            scope,
            group,
            registered: true,
            conditional: self.conditional,
            provenance: self.registering,
            at_import: self.importing_request,
            unsure_at: self.unsure_listing,
        });
    }

    /// `_pytest.pathlib.import_path`, importing a `conftest.py` or the test module: the
    /// `prepend` and `append` import modes put the directory its packages start in on `sys.path`
    fn import_path(&mut self, file: ProgramFile<'db>) {
        let Some(root) = file
            .file(self.db)
            .path(self.db)
            .as_system_path()
            .and_then(|path| self.package_root(path))
        else {
            return;
        };
        match self.import_mode {
            ImportMode::Prepend => {
                if self.sys_path_front.first() != Some(&root) {
                    self.sys_path_front.insert(0, root);
                }
            }
            ImportMode::Append => {
                if !self.sys_path_back.contains(&root) {
                    self.sys_path_back.push(root);
                }
            }
            ImportMode::Importlib => {}
        }
    }

    /// `_pytest.pathlib.resolve_pkg_root_and_module_name`, without namespace packages: the
    /// directory holding the outermost of the regular packages `path` is in, or its own directory
    /// when it is in none
    fn package_root(&self, path: &SystemPath) -> Option<SystemPathBuf> {
        let environment = self.program.resolver_environment(self.db);
        let mut root = path.parent()?;
        while root.file_name().is_some_and(is_identifier_name)
            && is_regular_package_at(self.db, environment, root)
        {
            root = root.parent()?;
        }
        Some(root.to_path_buf())
    }

    /// registers the plugins of every binding of a module's `pytest_plugins`, one of which it
    /// ends with, together in one group
    fn consider_alternatives(&mut self, bindings: &[PluginNames]) {
        let shared_group = self.shared_group;
        if shared_group.is_none() {
            self.next_group += 1;
            self.shared_group = Some(self.next_group);
        }
        let conditional = std::mem::replace(&mut self.conditional, true);
        for names in bindings {
            for name in names {
                self.import_plugin(name, NamedBy::Module);
            }
        }
        self.conditional = conditional;
        self.shared_group = shared_group;
    }

    /// `PytestPluginManager.consider_module`: imports the plugins `file`'s `pytest_plugins` names
    fn consider_module(&mut self, file: ProgramFile<'db>) {
        match module_generated_arguments(self.db, file) {
            None => {}
            Some(GeneratedArguments::Names(names)) => {
                for name in names {
                    if !self.generated.contains(name) {
                        self.generated.push(name.clone());
                    }
                }
            }
            Some(GeneratedArguments::Any) => {
                self.mark_unreadable(UnreadablePlugin::GeneratesArguments(self.describe(file)));
            }
        }
        let names = module_plugin_names(self.db, file);
        let outer = self.unsure_listing;
        if outer.is_none() && names.is_some_and(|names| !names.is_empty()) {
            self.unsure_listing =
                pytest_plugins_unsure_at(self.db, file).map(|range| (file, range));
        }
        match names {
            Some([]) => {}
            Some([names]) => {
                for name in names {
                    self.import_plugin(name, NamedBy::Module);
                }
            }
            Some(bindings) => self.consider_alternatives(bindings),
            None => {
                self.mark_unreadable(UnreadablePlugin::PluginsAttribute(self.describe(file)));
            }
        }
        self.unsure_listing = outer;
    }

    fn describe(&self, file: ProgramFile<'db>) -> Box<str> {
        file_to_module(self.db, file.resolver_file(self.db)).map_or_else(
            || Box::from(file.file(self.db).path(self.db).as_str()),
            |module| Box::from(module.name(self.db).as_str()),
        )
    }

    /// `PytestPluginManager.import_plugin`
    fn import_plugin(&mut self, name: &str, named_by: NamedBy) {
        if self.blocked.contains(name) {
            return;
        }
        let registered = self
            .registrations
            .iter()
            .find(|registration| registration.registered && &*registration.name == name)
            .map(|registration| {
                registration.conditional && Some(registration.group) != self.shared_group
            });
        if let Some(conditional_elsewhere) = registered {
            if conditional_elsewhere {
                self.mark_unreadable(UnreadablePlugin::ConditionalPlugin(name.into()));
            }
            return;
        }

        // what a module's `pytest_plugins` names is only ever imported as a module before pytest 9.2
        let considers_entry_points = match named_by {
            NamedBy::Argument => Some(true),
            NamedBy::Module => installed_pytest_version(self.db, self.program)
                .and_then(|version| version.has_change_of(9, 2)),
        };
        if considers_entry_points != Some(false) {
            let entry_points: Vec<_> =
                entry_point_index(self.db, self.program.resolver_environment(self.db))
                    .group(PYTEST_ENTRY_POINT_GROUP)
                    .iter()
                    .filter(|entry_point| &*entry_point.name == name)
                    .collect();
            // an entry point for the module of its own name is the same plugin either way
            if considers_entry_points.is_none()
                && entry_points.iter().any(|entry_point| {
                    !entry_point
                        .object_reference()
                        .is_some_and(|(module, attributes)| module == name && attributes.is_empty())
                })
            {
                self.mark_unreadable(UnreadablePlugin::EntryPointOrModule(name.into()));
                return;
            }
            match entry_points.as_slice() {
                [] => {}
                [entry_point] => {
                    self.load_entry_point(entry_point);
                    return;
                }
                // pluggy loads the first of them it finds, and skips the rest as a plugin is
                // registered under their name by then, so which loads is not known
                entry_points => {
                    let shared_group = self.shared_group;
                    let group = shared_group.unwrap_or_else(|| {
                        self.next_group += 1;
                        self.next_group
                    });
                    self.shared_group = Some(group);
                    self.entry_point_groups.insert(group);
                    let registering =
                        std::mem::replace(&mut self.registering, Provenance::SharedEntryPointName);
                    for entry_point in entry_points {
                        self.load_entry_point(entry_point);
                    }
                    self.registering = registering;
                    self.shared_group = shared_group;
                    return;
                }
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
            Some(file) if builtin => {
                let registering = std::mem::replace(&mut self.registering, Provenance::Core);
                self.add_registration(name, PluginScope::Module(file));
                self.registering = registering;
                self.consider_module(file);
            }
            Some(file) => self.register(name, PluginScope::Module(file)),
            // an import that fails registers nothing
            None => {}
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
        self.known_module_file(KnownModule::PytestConfig)
    }

    /// the file of the installed module `known`
    fn known_module_file(&self, known: KnownModule) -> Option<ProgramFile<'db>> {
        let module = resolve_real_module_confident(
            self.db,
            self.program.resolver_environment(self.db),
            &known.name(),
        )?;
        if !module.is_known(self.db, known) {
            return None;
        }
        Some(self.program.program_file(self.db, module.file(self.db)?))
    }

    /// imports `name` through `sys.path` as it stands
    fn resolve_module(&self, name: &str) -> Option<ProgramFile<'db>> {
        let additions = SysPathAdditions::new(
            self.db,
            self.sys_path_front.clone().into_boxed_slice(),
            self.sys_path_back.clone().into_boxed_slice(),
        );
        let module = resolve_real_module_with_sys_path_additions(
            self.db,
            self.program.resolver_environment(self.db),
            additions,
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
            // pytest's own `pytest_generate_tests` supplies what `parametrize` marks name. an
            // import that fails registers nothing
            if let Some(file) = self.resolve_module(&import_name) {
                self.registering = Provenance::Core;
                self.add_registration(name, PluginScope::Module(file));
                self.registering = Provenance::Other;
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
        self.import_plugin(name, NamedBy::Argument);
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
        self.shared_group = Some(self.next_group);
        self.entry_point_groups.insert(self.next_group);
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
                if entry_points
                    .iter()
                    .filter(|other| other.name == entry_point.name)
                    .nth(1)
                    .is_some()
                {
                    self.registering = Provenance::SharedEntryPointName;
                }
                self.load_entry_point(entry_point);
                self.registering = Provenance::Other;
            }
        }
        self.shared_group = None;
    }

    fn load_entry_point(&mut self, entry_point: &EntryPoint) {
        let Some((module, attributes)) = entry_point.object_reference() else {
            self.mark_unreadable(UnreadablePlugin::EntryPoint(entry_point.name.clone()));
            return;
        };
        // an import that fails registers nothing
        let Some(file) = self.resolve_module(module) else {
            return;
        };
        let scope = match attributes.as_slice() {
            [] => Some(PluginScope::Module(file)),
            [class] => end_of_scope_definition(self.db, file, class)
                .and_then(|definition| original_class_type(self.db, definition))
                .map(PluginScope::Class),
            _ => None,
        };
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

    /// registers the class `class` of `_pytest.legacypath` under `name`, as the module's hooks do
    /// wherever it is registered: as the core plugin `legacypath`, or under its module name where
    /// `-p no:legacypath` blocks that and `-p _pytest.legacypath` loads it again
    fn register_legacy_plugin(&mut self, name: &str, class: &str) {
        if self.blocked.contains(name) {
            return;
        }
        let Some(file) = self
            .registrations
            .iter()
            .find_map(|registration| match registration {
                Registration {
                    registered: true,
                    scope: PluginScope::Module(file),
                    ..
                } if file_to_module(self.db, file.resolver_file(self.db))
                    .is_some_and(|module| module.name(self.db) == "_pytest.legacypath") =>
                {
                    Some(*file)
                }
                _ => None,
            })
        else {
            return;
        };
        match end_of_scope_definition(self.db, file, class)
            .and_then(|definition| original_class_type(self.db, definition))
        {
            Some(class) => {
                self.registering = Provenance::Core;
                self.add_registration(name, PluginScope::Class(class));
                self.registering = Provenance::Other;
            }
            None => self.mark_unreadable(UnreadablePlugin::CorePlugin(name.into())),
        }
    }

    /// which asynchronous fixtures pytest-asyncio, under `mode`, and anyio run, given the plugins
    /// registered
    fn awaited_fixtures(&self, mode: AsyncioMode) -> AwaitedFixtures {
        if self.unreadable.is_some() {
            return AwaitedFixtures::Unknown;
        }
        let asyncio = self.known_module_file(KnownModule::PytestAsyncioPlugin);
        let anyio = self.known_module_file(KnownModule::AnyioPytestPlugin);
        let mut asyncio_registered = false;
        let mut asyncio_may_be_registered = false;
        let mut anyio_may_be_registered = false;
        for registration in &self.registrations {
            if !registration.registered || registration.provenance == Provenance::Core {
                continue;
            }
            if Some(registration.scope) == asyncio.map(PluginScope::Module) {
                asyncio_may_be_registered = true;
                asyncio_registered |= !registration.conditional
                    && registration.provenance != Provenance::SharedEntryPointName;
            } else if Some(registration.scope) == anyio.map(PluginScope::Module) {
                anyio_may_be_registered = true;
            }
        }
        let always = match mode {
            _ if !asyncio_registered => AwaitedKinds::None,
            AsyncioMode::Auto => AwaitedKinds::All,
            AsyncioMode::Strict => AwaitedKinds::Declared,
            AsyncioMode::Unknown => AwaitedKinds::None,
        };
        let sometimes = match mode {
            _ if anyio_may_be_registered => AwaitedKinds::All,
            _ if !asyncio_may_be_registered => AwaitedKinds::None,
            AsyncioMode::Strict => AwaitedKinds::Declared,
            AsyncioMode::Auto | AsyncioMode::Unknown => AwaitedKinds::All,
        };
        AwaitedFixtures::Known { always, sometimes }
    }

    /// what the `pytest_pycollect_makeitem` hooks of the plugins registered may do to the fixtures
    /// a test uses
    fn item_hooks(&self, mode: AsyncioMode) -> ItemHooks {
        let anyio = self.known_module_file(KnownModule::AnyioPytestPlugin);
        let asyncio = self.known_module_file(KnownModule::PytestAsyncioPlugin);
        let mut hooks = ItemHooks::default();
        for registration in &self.registrations {
            if !registration.registered || registration.provenance == Provenance::Core {
                continue;
            }
            if Some(registration.scope) == anyio.map(PluginScope::Module) {
                hooks.anyio = true;
            } else if Some(registration.scope) == asyncio.map(PluginScope::Module) {
                hooks.asyncio = match mode {
                    AsyncioMode::Strict => AsyncioItems::Marked,
                    AsyncioMode::Auto | AsyncioMode::Unknown => AsyncioItems::All,
                };
            } else if implements_hook(self.db, registration.scope, ITEM_HOOK) {
                hooks.other = true;
            }
        }
        hooks
    }

    /// which tests pytest-asyncio's `pytest_generate_tests` hook may parametrize under `mode`,
    /// with the plugin whose hook that is, or `None` when the hook may parametrize any test: its
    /// version is not one [`AsyncioCases`] describes, or its mode is not known, which includes
    /// one pytest-asyncio refuses
    fn asyncio_cases(&self, mode: AsyncioMode) -> Option<(AsyncioCases, Option<PluginScope<'db>>)> {
        let Some(asyncio) = self
            .known_module_file(KnownModule::PytestAsyncioPlugin)
            .map(PluginScope::Module)
        else {
            return Some((AsyncioCases::None, None));
        };
        let registered = self.registrations.iter().any(|registration| {
            registration.registered
                && registration.provenance != Provenance::Core
                && registration.scope == asyncio
        });
        if !registered || !implements_hook(self.db, asyncio, GENERATE_TESTS_HOOK) {
            return Some((AsyncioCases::None, None));
        }
        installed_loop_factory_release(self.db, self.program)?;
        match mode {
            AsyncioMode::Strict => Some((AsyncioCases::Marked, Some(asyncio))),
            AsyncioMode::Auto => Some((AsyncioCases::All, Some(asyncio))),
            AsyncioMode::Unknown => None,
        }
    }

    /// whether a registered plugin other than pytest's own implements a hook that may parametrize
    /// a test or give its cases ids, other than the `pytest_generate_tests` of `asyncio`
    fn case_hooks(&self, asyncio: Option<PluginScope<'db>>) -> bool {
        self.registrations.iter().any(|registration| {
            registration.registered
                && registration.provenance != Provenance::Core
                && CASE_HOOKS.iter().any(|hook| {
                    !(*hook == GENERATE_TESTS_HOOK && Some(registration.scope) == asyncio)
                        && implements_hook(self.db, registration.scope, hook)
                })
        })
    }

    /// whether a registered plugin other than pytest's own implements
    /// `pytest_asyncio_loop_factories`
    fn loop_factories(&self) -> bool {
        self.registrations.iter().any(|registration| {
            registration.registered
                && registration.provenance != Provenance::Core
                && implements_hook(self.db, registration.scope, LOOP_FACTORIES_HOOK)
        })
    }

    /// see [`SessionPlugins::calls_tests`]
    fn test_caller(&self) -> TestCaller {
        let anyio = self.known_module_file(KnownModule::AnyioPytestPlugin);
        let asyncio = self.known_module_file(KnownModule::PytestAsyncioPlugin);
        let plugin_calls = self.registrations.iter().any(|registration| {
            registration.registered
                && registration.provenance != Provenance::Core
                && Some(registration.scope) != anyio.map(PluginScope::Module)
                && Some(registration.scope) != asyncio.map(PluginScope::Module)
                && implements_non_wrapper_hook(self.db, registration.scope, PYFUNC_CALL_HOOK)
        });
        if plugin_calls {
            TestCaller::Plugin
        } else {
            TestCaller::Pytest
        }
    }

    fn finish(self, asyncio_mode: AsyncioMode) -> SessionPlugins<'db> {
        let awaited_fixtures = self.awaited_fixtures(asyncio_mode);
        let item_hooks = self.item_hooks(asyncio_mode);
        let (case_hooks, asyncio_cases, asyncio_hook) = match self.asyncio_cases(asyncio_mode) {
            Some((asyncio_cases, asyncio)) => (self.case_hooks(asyncio), asyncio_cases, asyncio),
            None => (true, AsyncioCases::None, None),
        };
        let loop_factories = self.loop_factories();
        let test_caller = self.test_caller();
        // the groups go latest first, while the plugins within one keep the index's order
        let groups: Vec<PluginGroup<'db>> = self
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
                PluginGroup {
                    plugins: scopes.into_boxed_slice(),
                    entry_points: group
                        .first()
                        .is_some_and(|first| self.entry_point_groups.contains(&first.group)),
                }
            })
            .collect();
        // a plugin registered otherwise too is certainly registered
        let mut may_not_load: Vec<PluginScope<'db>> = Vec::new();
        for registration in &self.registrations {
            if registration.provenance == Provenance::SharedEntryPointName
                && !may_not_load.contains(&registration.scope)
                && !self.registrations.iter().any(|other| {
                    other.scope == registration.scope
                        && other.provenance != Provenance::SharedEntryPointName
                })
            {
                may_not_load.push(registration.scope);
            }
        }

        // a plugin every run registers: not unregistered by a later block, nor registered for only
        // some bindings of a `pytest_plugins` or as an entry point whose name another shares
        let certain = |at_import: bool| {
            let mut scopes: Vec<PluginScope<'db>> = Vec::new();
            for registration in &self.registrations {
                if registration.registered
                    && !registration.conditional
                    && registration.provenance != Provenance::SharedEntryPointName
                    && registration.at_import == at_import
                    && registration.unsure_at.is_none()
                    && !scopes.contains(&registration.scope)
                {
                    scopes.push(registration.scope);
                }
            }
            scopes
        };
        let mut unsure_listings: Vec<UnsureListing<'db>> = Vec::new();
        for registration in &self.registrations {
            if let Some((file, range)) = registration.unsure_at
                && !unsure_listings
                    .iter()
                    .any(|listing| listing.plugin == registration.scope)
            {
                unsure_listings.push(UnsureListing {
                    plugin: registration.scope,
                    file,
                    range,
                });
            }
        }
        let before_import = certain(false);
        let at_import: Vec<PluginScope<'db>> = certain(true)
            .into_iter()
            .filter(|scope| !before_import.contains(scope))
            .collect();

        SessionPlugins {
            groups: groups.into_boxed_slice(),
            before_import: before_import.into_boxed_slice(),
            at_import: at_import.into_boxed_slice(),
            unsure_listings: unsure_listings.into_boxed_slice(),
            may_not_load: may_not_load.into_boxed_slice(),
            unreadable: self.unreadable,
            unread_plugin: self.unread_plugin,
            generated: self.generated.into_boxed_slice(),
            awaited_fixtures,
            item_hooks,
            conftests: Box::default(),
            conftest_loading: ConftestLoading::Certain,
            usefixtures: Some(Box::default()),
            case_hooks,
            asyncio_cases,
            asyncio_hook,
            loop_factories,
            test_caller,
            asyncio_stops: AsyncioStops::default(),
            ids: Some(IdOptions::default()),
            before_pytest_9: false,
            marks: None,
        }
    }
}

/// the hooks through which a plugin may parametrize a test, or give its cases ids
pub(super) const CASE_HOOKS: [&str; 2] = [GENERATE_TESTS_HOOK, "pytest_make_parametrize_id"];

/// pytest-asyncio's hook giving the loop factories it parametrizes a test by (see
/// [`AsyncioCases`])
pub(super) const LOOP_FACTORIES_HOOK: &str = "pytest_asyncio_loop_factories";

/// a release of pytest-asyncio whose `pytest_generate_tests` hook [`AsyncioCases`] describes
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, get_size2::GetSize, salsa::SalsaValue)]
enum LoopFactoryRelease {
    /// 1.4
    V1_4,
    /// 1.5
    V1_5,
}

impl LoopFactoryRelease {
    /// the release a version of pytest-asyncio is, as its distribution's `METADATA` spells it: a
    /// final release of 1.4 or 1.5, whose version is numbers alone, not a pre-release, a
    /// development or post release, or one with a local label
    fn of_version(version: &str) -> Option<Self> {
        if !version
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
        {
            return None;
        }
        let mut parts = version.split('.');
        match (parts.next(), parts.next()) {
            (Some("1"), Some("4")) => Some(Self::V1_4),
            (Some("1"), Some("5")) => Some(Self::V1_5),
            _ => None,
        }
    }

    /// the values `pytest_configure` takes for `asyncio_default_fixture_loop_scope` beyond the
    /// scopes
    fn fixture_scopes(self) -> &'static [&'static str] {
        match self {
            Self::V1_4 => &[],
            Self::V1_5 => &["fixture-scope"],
        }
    }

    /// the warning `pytest_configure` issues when `asyncio_default_fixture_loop_scope` is unset
    /// (`_DEFAULT_FIXTURE_LOOP_SCOPE_UNSET`)
    fn unset_scope_warning(self) -> IssuedWarning<'static> {
        IssuedWarning {
            categories: &[
                "Warning",
                "UserWarning",
                "DeprecationWarning",
                "pytest.PytestWarning",
                "pytest.PytestDeprecationWarning",
                "_pytest.warning_types.PytestWarning",
                "_pytest.warning_types.PytestDeprecationWarning",
            ],
            message: match self {
                Self::V1_4 => {
                    "The configuration option \"asyncio_default_fixture_loop_scope\" is unset.\n\
                     The event loop scope for asynchronous fixtures will default to the \"fixture\" \
                     caching scope. Future versions of pytest-asyncio will default the loop scope \
                     for asynchronous fixtures to \"function\" scope. Set the default fixture loop \
                     scope explicitly in order to avoid unexpected behavior in the future. Valid \
                     fixture loop scopes are: \"function\", \"class\", \"module\", \"package\", \
                     \"session\"\n"
                }
                Self::V1_5 => {
                    "The configuration option \"asyncio_default_fixture_loop_scope\" is unset.\n\
                     The event loop scope for asynchronous fixtures will default to the fixture \
                     scope. Future versions of pytest-asyncio will default the loop scope for \
                     asynchronous fixtures to \"function\" scope. Set the default fixture loop \
                     scope explicitly in order to avoid unexpected behavior in the future. Valid \
                     fixture loop scopes are: \"function\", \"class\", \"module\", \"package\", \
                     \"session\". Set it to \"fixture-scope\" to keep the current behavior.\n"
                }
            },
            message_complete: true,
            module: Some("pytest_asyncio.plugin"),
        }
    }
}

/// the warning pytest-asyncio 1.4 and 1.5 issue through the item of an asynchronous generator test
/// they run as they collect it (`AsyncGenerator._from_function`), whose message ends with the
/// test's name. `Node.warn` issues it from the module named after the test's file
const ASYNC_GENERATOR_WARNING: IssuedWarning<'static> = IssuedWarning {
    categories: &[
        "Warning",
        "UserWarning",
        "pytest.PytestWarning",
        "pytest.PytestCollectionWarning",
        "_pytest.warning_types.PytestWarning",
        "_pytest.warning_types.PytestCollectionWarning",
    ],
    message: "Tests based on asynchronous generators are not supported. ",
    message_complete: false,
    module: None,
};

/// the release of the installed pytest-asyncio, as the `METADATA` of its distribution records it,
/// where it is one [`AsyncioCases`] describes. its version is read there because pytest-asyncio
/// 1.1 and later records it nowhere else
#[salsa::tracked(returns(copy), heap_size = ruff_memory_usage::heap_size)]
fn installed_loop_factory_release<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
) -> Option<LoopFactoryRelease> {
    let _home =
        super::project::HomeComputation::enter("pytest::plugins::installed_loop_factory_release");
    let module = resolve_real_module_confident(
        db,
        program.resolver_environment(db),
        &KnownModule::PytestAsyncioPlugin.name(),
    )
    .filter(|module| module.is_known(db, KnownModule::PytestAsyncioPlugin))?;
    let version =
        installed_distribution_version(db, module, &DistributionName::new("pytest-asyncio"))?;
    LoopFactoryRelease::of_version(&version)
}

/// the hook through which a plugin may make a test's item, or mark its function first
pub(super) const ITEM_HOOK: &str = "pytest_pycollect_makeitem";

/// the hook that calls a test, which pytest's own implementation does with the arguments it set up
pub(super) const PYFUNC_CALL_HOOK: &str = "pytest_pyfunc_call";

/// whether the plugin `scope` may implement the hook `name`: it binds that name, other than through
/// an import that fails, or a module binds a function a `hookimpl(specname=...)` decorator
/// registers under it
pub(super) fn implements_hook<'db>(db: &'db dyn Db, scope: PluginScope<'db>, name: &str) -> bool {
    match scope {
        PluginScope::Module(file) => {
            binds_hook(db, global_scope(db, file), name)
                || specnamed_hooks(db, file)
                    .implementing(name)
                    .next()
                    .is_some()
        }
        PluginScope::Class(class) => class.iter_mro(db).any(|base| match base {
            ClassBase::Dynamic(_) => true,
            base => base
                .into_class()
                .and_then(|base| base.static_class_literal_and_specialization(db))
                .is_some_and(|(base, _)| binds_hook(db, base.body_scope(db), name)),
        }),
    }
}

/// whether the plugin `scope` may implement the hook `name` other than as a wrapper (see
/// [`is_hook_wrapper`]): it binds that name to something other than a hook wrapper, or a module
/// binds a function a `hookimpl(specname=...)` decorator registers under it that is not one
///
/// a wrapper runs around the other implementations, and only changes what they are handed by
/// writing pytest's state, such as an item's `funcargs`. one that is not a wrapper, of a hook that
/// takes the first result, runs in place of those after it, such as pytest's own
pub(super) fn implements_non_wrapper_hook<'db>(
    db: &'db dyn Db,
    scope: PluginScope<'db>,
    name: &str,
) -> bool {
    match scope {
        PluginScope::Module(file) => {
            binds_non_wrapper_hook(db, global_scope(db, file), name)
                || specnamed_hooks(db, file)
                    .implementing(name)
                    .any(|definition| !is_hook_wrapper(db, definition))
        }
        // pytest finds the hook on the class as `getattr` does, through the first class of its
        // hierarchy that binds the name
        PluginScope::Class(class) => {
            for base in class.iter_mro(db) {
                let base = match base {
                    ClassBase::Dynamic(_) => return true,
                    base => base
                        .into_class()
                        .and_then(|base| base.static_class_literal_and_specialization(db)),
                };
                if let Some((base, _)) = base
                    && binds_hook(db, base.body_scope(db), name)
                {
                    return binds_non_wrapper_hook(db, base.body_scope(db), name);
                }
            }
            false
        }
    }
}

/// whether `scope` binds the hook `name` to something other than a hook wrapper: a binding that is
/// not a function is not known to be one. an import that fails binds nothing (see
/// [`is_unresolved_import`])
fn binds_non_wrapper_hook<'db>(db: &'db dyn Db, scope: ScopeId<'db>, name: &str) -> bool {
    let table = place_table(db, scope);
    let Some(symbol) = table
        .symbol_id(name)
        .filter(|symbol| table.symbol(*symbol).is_bound())
    else {
        return false;
    };
    let resolution = DefinitionResolution::from_bindings(
        db,
        use_def_map(db, scope).end_of_scope_symbol_bindings(symbol),
    );
    let definitions = resolution.definitions();
    definitions.is_empty()
        || definitions.iter().any(|definition| {
            !is_unresolved_import(db, *definition) && !is_hook_wrapper(db, *definition)
        })
}

/// whether `definition` is a function a `hookimpl(wrapper=True)` or `hookimpl(hookwrapper=True)`
/// decorator marks as a hook wrapper, which pluggy runs around the other implementations of the
/// hook. a value of the option that is not the literal `True` is not read
fn is_hook_wrapper<'db>(db: &'db dyn Db, definition: Definition<'db>) -> bool {
    let DefinitionKind::Function(function) = definition.kind(db) else {
        return false;
    };
    let module = parsed_module(db, definition.python_file(db)).load(db);
    let env = ProgramEnvironment::from_file(definition.program_file(db));
    function
        .node(&module)
        .decorator_list
        .iter()
        .any(|decorator| {
            let ast::Expr::Call(call) = &decorator.expression else {
                return false;
            };
            ["wrapper", "hookwrapper"].into_iter().any(|option| {
                call.arguments.find_keyword(option).is_some_and(|keyword| {
                    matches!(
                        keyword.value,
                        ast::Expr::BooleanLiteral(ast::ExprBooleanLiteral { value: true, .. })
                    )
                })
            }) && is_hookimpl_marker(
                db,
                &env,
                definition,
                super::decorator_expression_type(db, definition, &call.func),
            )
        })
}

/// whether `scope` binds the hook `name`: an import that fails binds nothing (see
/// [`is_unresolved_import`])
fn binds_hook<'db>(db: &'db dyn Db, scope: ScopeId<'db>, name: &str) -> bool {
    let table = place_table(db, scope);
    let Some(symbol) = table
        .symbol_id(name)
        .filter(|symbol| table.symbol(*symbol).is_bound())
    else {
        return false;
    };
    let resolution = DefinitionResolution::from_bindings(
        db,
        use_def_map(db, scope).end_of_scope_symbol_bindings(symbol),
    );
    let definitions = resolution.definitions();
    definitions.is_empty()
        || definitions
            .iter()
            .any(|definition| !is_unresolved_import(db, *definition))
}

/// the names of `_pytest.config.default_plugins`, in registration order
#[salsa::tracked(returns(as_deref), heap_size=ruff_memory_usage::heap_size)]
pub(super) fn core_plugin_names<'db>(
    db: &'db dyn Db,
    config_file: ProgramFile<'db>,
) -> Option<Box<[Box<str>]>> {
    let _home = super::project::HomeComputation::enter("pytest::plugins::core_plugin_names");
    let module = parsed_module(db, config_file.python_file(db)).load(db);
    let mut names = Vec::new();
    static_string_elements(db, config_file, &module, "default_plugins", &mut names, 0)?;
    Some(names.into_boxed_slice())
}

/// the names of `_pytest.config.builtin_plugins`: since pytest 9 a set display such as
/// `{*default_plugins, "pytester"}`, and before it `set(default_plugins)` followed by a
/// `builtin_plugins.add("pytester")` for each name it adds
#[salsa::tracked(returns(as_deref), heap_size=ruff_memory_usage::heap_size)]
fn builtin_plugin_names<'db>(
    db: &'db dyn Db,
    config_file: ProgramFile<'db>,
) -> Option<Box<[Box<str>]>> {
    let _home = super::project::HomeComputation::enter("pytest::plugins::builtin_plugin_names");
    let module = parsed_module(db, config_file.python_file(db)).load(db);
    let definition = end_of_scope_definition(db, config_file, "builtin_plugins")?;
    let mut names = Vec::new();
    match assigned_value(db, definition, &module)? {
        ast::Expr::Call(call)
            if call
                .func
                .as_name_expr()
                .is_some_and(|name| name.id == "set")
                && !binds_symbol(db, config_file, "set")
                && call.arguments.keywords.is_empty() =>
        {
            let [elements] = &*call.arguments.args else {
                return None;
            };
            collect_string_elements(db, config_file, &module, elements, &mut names, 0)?;
        }
        display => collect_string_elements(db, config_file, &module, display, &mut names, 0)?,
    }
    // a statement of the module that changes the set some other way leaves it unknown
    for statement in module.suite() {
        let Some(call) = statement
            .as_expr_stmt()
            .and_then(|statement| statement.value.as_call_expr())
        else {
            continue;
        };
        let Some(method) = call.func.as_attribute_expr().filter(|method| {
            method
                .value
                .as_name_expr()
                .is_some_and(|name| name.id == "builtin_plugins")
        }) else {
            continue;
        };
        match (method.attr.as_str(), &*call.arguments.args) {
            ("add", [ast::Expr::StringLiteral(name)]) if call.arguments.keywords.is_empty() => {
                names.push(Box::from(name.value.to_str()));
            }
            _ => return None,
        }
    }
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

/// the plugin names one binding of `pytest_plugins` holds
type PluginNames = Box<[Box<str>]>;

/// the plugin names each binding of a module's `pytest_plugins` that it may end with holds, one
/// list for each different binding: none when it binds no `pytest_plugins`, and `None` when one of
/// them is not a static sequence of names
///
/// a binding only an `if TYPE_CHECKING:` block makes is none python makes, and an import that fails
/// binds nothing
#[salsa::tracked(returns(as_deref), heap_size=ruff_memory_usage::heap_size)]
fn module_plugin_names<'db>(db: &'db dyn Db, file: ProgramFile<'db>) -> Option<Box<[PluginNames]>> {
    let _home = super::project::HomeComputation::enter("pytest::plugins::module_plugin_names");
    let scope = global_scope(db, file);
    let table = place_table(db, scope);
    let Some(symbol) = table
        .symbol_id("pytest_plugins")
        .map(|symbol| table.symbol(symbol))
        .filter(|symbol| symbol.is_bound())
    else {
        return Some(Box::default());
    };
    let Some(resolution) = definitions_for_module_global(db, file, "pytest_plugins") else {
        return Some(Box::default());
    };

    let module = parsed_module(db, file.python_file(db)).load(db);
    let mut bindings: Vec<PluginNames> = Vec::new();
    for &definition in resolution.definitions() {
        if !may_exist_at_runtime(db, definition) || is_unresolved_import(db, definition) {
            continue;
        }
        let names = binding_plugin_names(db, definition, &module, symbol)?;
        if !bindings.contains(&names) {
            bindings.push(names);
        }
    }
    Some(bindings.into_boxed_slice())
}

/// where `file` first binds `pytest_plugins`, where it does not bind it once and for all (see
/// [`binds_surely`]), so that pytest may read another binding of it, or none
fn pytest_plugins_unsure_at<'db>(db: &'db dyn Db, file: ProgramFile<'db>) -> Option<TextRange> {
    let resolution = definitions_for_module_global(db, file, "pytest_plugins")?;
    match resolution.definitions() {
        [definition] if binds_surely(db, *definition) => None,
        definitions => {
            let module = parsed_module(db, file.python_file(db)).load(db);
            definitions
                .first()
                .map(|definition| definition.focus_range(db, &module).range())
        }
    }
}

/// the plugin names one binding of `pytest_plugins` holds, `None` when they are not static
///
/// a list anything else in the module refers to may have been changed since, so it is not static.
/// a value written some other way, such as an imported one, holds what its type says when that is
/// a literal string or a tuple of them, neither of which anything can change
fn binding_plugin_names<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    module: &ParsedModuleRef,
    symbol: &Symbol,
) -> Option<PluginNames> {
    let literal_elements = |elements: &[ast::Expr]| -> Option<PluginNames> {
        elements
            .iter()
            .map(|element| Some(Box::from(element.as_string_literal_expr()?.value.to_str())))
            .collect()
    };
    match assigned_value(db, definition, module) {
        Some(ast::Expr::StringLiteral(literal)) => Some(plugin_specs(literal.value.to_str())),
        Some(ast::Expr::List(list)) => {
            if symbol.is_used() {
                None
            } else {
                literal_elements(&list.elts)
            }
        }
        Some(ast::Expr::Tuple(tuple)) => {
            literal_elements(&tuple.elts).or_else(|| plugin_names_of_type(db, definition))
        }
        _ => plugin_names_of_type(db, definition),
    }
}

/// the plugin names a binding holds by its type: a literal string, or a tuple of them
fn plugin_names_of_type<'db>(db: &'db dyn Db, definition: Definition<'db>) -> Option<PluginNames> {
    let ty = binding_type(db, definition);
    if let Some(literal) = ty.as_string_literal() {
        return Some(plugin_specs(literal.value(db)));
    }
    let environment = ProgramEnvironment::from_definition(definition);
    ty.tuple_instance_spec(db, &environment)?
        .as_fixed_length()?
        .all_elements()
        .iter()
        .map(|element| Some(Box::from(element.as_string_literal()?.value(db))))
        .collect()
}

/// `_get_plugin_specs_as_list`, which splits a string at its commas without stripping the names
fn plugin_specs(specs: &str) -> PluginNames {
    if specs.is_empty() {
        Box::default()
    } else {
        specs.split(',').map(Box::from).collect()
    }
}

/// python's `str.isidentifier`, which a keyword passes
fn is_identifier_name(name: &str) -> bool {
    let mut characters = name.chars();
    characters.next().is_some_and(is_identifier_start) && characters.all(is_identifier_continuation)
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

/// whether `ty` is an instance of pluggy's `HookimplMarker`, as `pytest.hookimpl` is, resolved where
/// `definition` is
pub(super) fn is_hookimpl_marker<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    definition: Definition<'db>,
    ty: Type<'db>,
) -> bool {
    pluggy_class(db, definition.program_file(db), "HookimplMarker")
        .is_some_and(|marker| is_instance_of(db, env, ty, marker))
}

/// the class pluggy's module binds to `name`, as `file` resolves pluggy
pub(super) fn pluggy_class<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    name: &str,
) -> Option<ClassLiteral<'db>> {
    module_class(db, file, "pluggy", name)
}

/// the class the module `module` binds to `name`, as `file` resolves the module
pub(super) fn module_class<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    module: &str,
    name: &str,
) -> Option<ClassLiteral<'db>> {
    let importing = ImportingFile::File(file.file(db), file.resolver_environment(db));
    let module = ModuleName::new(module)
        .and_then(|module| resolve_module(db, importing, &module))
        .and_then(|module| module.file(db))?;
    let module = ProgramFile::new(db, module, file.program(db));
    let env = ProgramEnvironment::from_file(file);
    let crate::place::Place::Defined(class) = crate::place::imported_symbol(
        db,
        &env,
        crate::place::ModuleGlobals::File(module),
        name,
        None,
    )
    .place
    else {
        return None;
    };
    match class.ty {
        Type::ClassLiteral(class) => Some(class),
        _ => None,
    }
}

/// whether `ty` is an instance of `class` or of a subclass of it
pub(super) fn is_instance_of<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
    class: ClassLiteral<'db>,
) -> bool {
    ty.nominal_class(db, env).is_some_and(|nominal| {
        nominal
            .iter_mro(db)
            .filter_map(ClassBase::into_class)
            .any(|base| base.class_literal(db) == class)
    })
}

/// the functions a module binds at module level that pytest registers under the name a
/// `hookimpl(specname=...)` decorator gives, each with that name, `None` when it is not a literal
#[derive(Debug, Default, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct SpecnamedHooks<'db> {
    hooks: Box<[(Option<Name>, Definition<'db>)]>,
}

impl<'db> SpecnamedHooks<'db> {
    /// every function registered under a hook
    pub(super) fn implementing_any(&self) -> impl Iterator<Item = Definition<'db>> + '_ {
        self.hooks.iter().map(|(_, definition)| *definition)
    }

    /// every function registered under a hook, with the hook's name where it is a literal
    pub(super) fn named(&self) -> impl Iterator<Item = (Option<&Name>, Definition<'db>)> + '_ {
        self.hooks
            .iter()
            .map(|(hook, definition)| (hook.as_ref(), *definition))
    }

    /// the functions that may implement the hook `hook`
    pub(super) fn implementing<'a>(
        &'a self,
        hook: &'a str,
    ) -> impl Iterator<Item = Definition<'db>> + 'a {
        self.hooks
            .iter()
            .filter(move |(specname, _)| specname.as_ref().is_none_or(|specname| specname == hook))
            .map(|(_, definition)| *definition)
    }
}

/// the functions `file` binds at module level under a hook name of their decorator's (see
/// [`SpecnamedHooks`])
#[salsa::tracked(returns(ref), heap_size = ruff_memory_usage::heap_size)]
pub(super) fn specnamed_hooks<'db>(db: &'db dyn Db, file: ProgramFile<'db>) -> SpecnamedHooks<'db> {
    let _home = super::project::HomeComputation::enter("pytest::plugins::specnamed_hooks");
    let module = parsed_module(db, file.python_file(db)).load(db);
    let index = ty_python_core::semantic_index(db, file);
    let env = ProgramEnvironment::from_file(file);
    let mut hooks = Vec::new();
    let mut statements: Vec<&ast::Stmt> = module.suite().iter().collect();
    while let Some(statement) = statements.pop() {
        match statement {
            // pytest registers no attribute of a plugin whose name does not start with `pytest_`
            // as a hook, whatever its marker says (`PytestPluginManager.parse_hookimpl_opts`)
            ast::Stmt::FunctionDef(function) if function.name.starts_with("pytest_") => {
                let Some(definition) = index
                    .try_definitions(db, ast::AnyNodeRef::from(statement))
                    .and_then(|definitions| definitions.first().copied())
                else {
                    continue;
                };
                for decorator in &function.decorator_list {
                    let ast::Expr::Call(call) = &decorator.expression else {
                        continue;
                    };
                    let Some(specname) = call.arguments.find_keyword("specname") else {
                        continue;
                    };
                    if !is_hookimpl_marker(
                        db,
                        &env,
                        definition,
                        super::decorator_expression_type(db, definition, &call.func),
                    ) {
                        continue;
                    }
                    let specname = match &specname.value {
                        ast::Expr::StringLiteral(literal) => {
                            Some(Name::new(literal.value.to_str()))
                        }
                        _ => None,
                    };
                    hooks.push((specname, definition));
                }
            }
            ast::Stmt::If(node) => {
                statements.extend(&node.body);
                for clause in &node.elif_else_clauses {
                    statements.extend(&clause.body);
                }
            }
            ast::Stmt::Try(node) => {
                statements.extend(&node.body);
                statements.extend(&node.orelse);
                statements.extend(&node.finalbody);
                for handler in &node.handlers {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    statements.extend(&handler.body);
                }
            }
            ast::Stmt::With(node) => statements.extend(&node.body),
            _ => {}
        }
    }
    SpecnamedHooks {
        hooks: hooks.into_boxed_slice(),
    }
}

/// the definitions of the hook `hook` the module `file` binds once it has run: those bound to the
/// hook's name, and the functions a `hookimpl(specname=...)` decorator registers under it. `None`
/// when what the name holds is not read
pub(super) fn module_hook_definitions<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    hook: &str,
) -> Option<Vec<Definition<'db>>> {
    let mut definitions = if binds_symbol(db, file, hook) {
        super::marks::module_definitions(db, file, hook)?
    } else {
        Vec::new()
    };
    for definition in specnamed_hooks(db, file).implementing(hook) {
        if !definitions.contains(&definition) {
            definitions.push(definition);
        }
    }
    Some(definitions)
}

/// whether `definition` is what its scope holds its name bound to once the scope has run, on every
/// way it may run: a binding made by a statement at the top of the scope that makes it whenever it
/// completes, an import, a `class`, a `def` or an assignment, rather than one inside an `if`, a
/// `try`, a loop or a `with`, with no binding of the name below it, nothing that unbinds it, as a
/// `del` does, and no other scope declaring it `global` or `nonlocal`. a function's scope binds the
/// name nowhere else, as what reads it there may run before a later binding
///
/// which bindings the checker takes to run is not read: it takes `TYPE_CHECKING` to be true and the
/// python version and platform to be the configured ones, which a run may not share
pub(super) fn binds_surely<'db>(db: &'db dyn Db, definition: Definition<'db>) -> bool {
    let scope = definition.scope(db);
    let file = definition.program_file(db);
    let module = parsed_module(db, file.python_file(db)).load(db);
    let node = scope.node(db);
    let body: &[ast::Stmt] = match node {
        NodeWithScopeKind::Module => module.suite(),
        NodeWithScopeKind::Class(class) => &class.node(&module).body,
        NodeWithScopeKind::Function(function) => &function.node(&module).body,
        _ => return false,
    };
    let place = definition.place(db);
    let Some(symbol) = place.as_symbol() else {
        return false;
    };
    let range = definition.full_range(db, &module).range();
    let Some(statement) = body
        .iter()
        .find(|statement| statement.range().contains_range(range))
    else {
        return false;
    };
    if !matches!(
        (definition.kind(db), statement),
        (DefinitionKind::Import(_), ast::Stmt::Import(_))
            | (DefinitionKind::ImportFrom(_), ast::Stmt::ImportFrom(_))
            | (DefinitionKind::Class(_), ast::Stmt::ClassDef(_))
            | (DefinitionKind::Function(_), ast::Stmt::FunctionDef(_))
            | (DefinitionKind::Assignment(_), ast::Stmt::Assign(_))
            | (
                DefinitionKind::AnnotatedAssignment(_),
                ast::Stmt::AnnAssign(_)
            )
    ) {
        return false;
    }
    let use_def = use_def_map(db, scope);
    if use_def.deletions().any(|(_, deleted)| deleted == place) {
        return false;
    }
    let in_stub = definition.file(db).is_stub(db);
    let in_function = matches!(node, NodeWithScopeKind::Function(_));
    let rebound = use_def.definitions_with_usage().any(|(_, other, _)| {
        other != definition
            && other.place(db) == place
            && other.kind(db).category(in_stub, &module).is_binding()
            && (in_function
                || other.full_range(db, &module).range().end() > statement.range().start())
    });
    if rebound {
        return false;
    }
    let name = place_table(db, scope).symbol(symbol).name();
    let file_scope = scope.file_scope_id(db);
    let in_module = matches!(node, NodeWithScopeKind::Module);
    !semantic_index(db, file).scope_ids().any(|other| {
        let table = place_table(db, other);
        other.file_scope_id(db) != file_scope
            && table.symbol_id(name).is_some_and(|id| {
                let declared = table.symbol(id);
                (in_module && declared.is_global()) || (in_function && declared.is_nonlocal())
            })
    })
}

#[cfg(test)]
mod tests {
    use super::LoopFactoryRelease;

    #[test]
    fn a_loop_factory_release_is_a_final_release_of_1_4_or_1_5() {
        for (version, release) in [
            ("1.4.0", Some(LoopFactoryRelease::V1_4)),
            ("1.4.2", Some(LoopFactoryRelease::V1_4)),
            ("1.5.0", Some(LoopFactoryRelease::V1_5)),
            ("1.5", Some(LoopFactoryRelease::V1_5)),
            ("1.5.0.1", Some(LoopFactoryRelease::V1_5)),
            ("1.3.0", None),
            ("1.6.0", None),
            ("2.5.0", None),
            ("1", None),
            ("1.5.0rc1", None),
            ("1.5.0a1", None),
            ("1.5.0.dev3", None),
            ("1.5.0.post1", None),
            ("1.5.0+local", None),
            ("1.5.", None),
            ("1..5", None),
            ("", None),
        ] {
            assert_eq!(
                LoopFactoryRelease::of_version(version),
                release,
                "{version}"
            );
        }
    }
}
