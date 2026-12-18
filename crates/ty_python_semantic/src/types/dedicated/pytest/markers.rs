//! the markers a pytest session registers, and the marks pytest refuses by their name as a test
//! module is imported
//!
//! a marker is registered by a line `name(signature): description` of the `markers` option, which
//! the configuration gives and plugins add to through `Config.addinivalue_line("markers", line)`.
//! pytest's own plugins register theirs from their `pytest_configure`, and so do plugins and
//! `conftest.py` files, from any of their hooks
//!
//! a mark is made by `MarkGenerator.__getattr__`, as an attribute `pytest.mark` does not otherwise
//! have. once pytest is configured, which it is before it imports a test module, it refuses a mark
//! no marker is registered for under strict markers (see [`MarkStrictness`]), and a misspelling of
//! `parametrize` whatever the options say. a name that starts with `_` is refused before anything
//! else. any of these fails the import, so pytest collects none of the module's tests
//!
//! the markers that may be registered are read off what every plugin and `conftest.py` a run may
//! load registers, whether or not a given run loads it, so that a marker is unregistered only
//! where no run registers it: a `conftest.py` of another directory registers its markers for every
//! module a run collects after it. the markers a run of a module itself registers are the ones
//! the editor offers
//!
//! a hook's registrations are read by following what holds the configuration, the plugin manager
//! or the parser through its body: a hook parameter its specification says is one of these,
//! whatever its annotation says, a value whose type may be one, a name bound to one, and the
//! parameters of a function or a constructor it is handed to. every use of what holds it is read,
//! and the registrations are not known, so no mark is refused for its name, unless each use is one
//! whose effect is read: a call of `addinivalue_line` with literal arguments, which registers its
//! line, a call of `getini` or of the parser's `addini` for another option, a call of another
//! method of the configuration, which is pytest's own and registers nothing, an attribute read
//! other than the plugin manager, the parser and the options, a test of its truth or a comparison,
//! a binding of a local name, handing it to a function, method or class whose code is read in
//! turn, to pytest's own code, to a hook of pytest's through pluggy's `HookCaller`, or to a builtin
//! that only reads it, a use of the plugin manager to register an instance of a class the hook
//! constructs, whose hooks are read, or to read what it holds other than its plugins. anything
//! else, such as a bound `addinivalue_line` used as a value, the list `getini("markers")` returns,
//! storing what holds the configuration in an attribute, a container or a global, a closure over
//! it, a hook a plugin specifies, the plugins the plugin manager hands out, registering a plugin
//! the hook does not construct, or handing it to code that is not read, leaves the markers
//! unknown. so does code that writes the private state of `pytest.mark`, which pytest checks a
//! mark's name against, and a `--confcutdir` of `addopts`, which may have pytest load a
//! `conftest.py` above the configuration. writing the options or the arguments of the command
//! line, which a pytest older than 9.0 reads strict markers from, leaves whether pytest refuses an
//! unregistered mark unknown under such a pytest
//!
//! a mark is reported only where pytest certainly imports the module once it is configured: no
//! module pytest may import before, a plugin, a `conftest.py` or a package that holds one, or a
//! module of the project any of these imports, imports it, nor may import modules by a name only
//! known as it runs or through an import that does not resolve

use ruff_db::files::File;
use ruff_db::parsed::parsed_module;
use ruff_python_ast::name::Name;
use ruff_python_ast::statement_visitor::{StatementVisitor, walk_stmt};
use ruff_python_ast::visitor::{Visitor, walk_expr};
use ruff_python_ast::{self as ast};
use ruff_text_size::{Ranged, TextRange};
use rustc_hash::{FxHashMap, FxHashSet};
use ty_module_resolver::{ImportingFile, file_to_module, resolve_module};
use ty_python_core::definition::{Definition, DefinitionKind, DefinitionState};
use ty_python_core::scope::{NodeWithScopeRef, ScopeId, ScopeKind};
use ty_python_core::{
    Program, ProgramFile, SemanticIndex, global_scope, place_table, semantic_index, use_def_map,
};

use super::config::MarkStrictness;
use super::fixtures::{end_of_scope_definition, installed_pytest_version};
use super::nodes::{
    HookTyping, Resolved, class_hook_definitions, definition_values, hook_specification,
    resolved_values, specified_parameter_types, with_registered,
};
use super::plugins::{
    PluginScope, binds_symbol, installed_plugins, is_instance_of, module_class,
    module_hook_definitions, session_plugins, specnamed_hooks,
};
use super::project_index::{module_index, project_modules};
use super::{is_mark_generator, is_standard_library};
use crate::Db;
use crate::place::Place;
use crate::types::original_class_type;
use crate::types::subclass_of::SubclassOfInner;
use crate::types::{ClassBase, ClassLiteral, MemberLookupPolicy, ProgramEnvironment, Type};

/// a marker a session registers
#[derive(Debug, Clone, Eq, PartialEq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct RegisteredMarker {
    pub(super) name: Name,
    /// the line that registers it
    pub(super) line: Box<str>,
    /// where the line is written: a line of the `markers` option of a configuration file, or a
    /// call of `addinivalue_line`. `None` for a line an `-o` of `addopts` gives
    pub(super) site: Option<(File, TextRange)>,
}

impl RegisteredMarker {
    /// the marker `line` registers, as `Config._iter_registered_markers` reads it: its name is
    /// what comes before the first `:` and the first `(` after that
    fn new(line: &str, site: Option<(File, TextRange)>) -> Self {
        let signature = line.split(':').next().unwrap_or_default();
        Self {
            name: Name::new(signature.split('(').next().unwrap_or_default().trim()),
            line: Box::from(line),
            site,
        }
    }

    /// what `pytest --markers` lists of the marker, after `@pytest.mark.`: the line up to its first
    /// `:`, then the `:` and the rest, which pytest 9.2 strips and sets apart by a space
    pub(super) fn listed(&self, strips_description: bool) -> String {
        let (head, rest) = match self.line.split_once(':') {
            Some((head, rest)) => (head, rest),
            None => (&*self.line, ""),
        };
        if strips_description {
            let rest = rest.trim();
            if rest.is_empty() {
                format!("{head}:")
            } else {
                format!("{head}: {rest}")
            }
        } else {
            format!("{head}:{rest}")
        }
    }

    /// what the line says of the marker, after its first `:`
    pub(super) fn description(&self) -> &str {
        self.line
            .split_once(':')
            .map_or("", |(_, description)| description.trim())
    }
}

/// the markers a plugin or a function registers
#[derive(Debug, Default, Clone, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct Registrations {
    markers: Box<[RegisteredMarker]>,
    /// whether it may register markers that are not read
    unreadable: bool,
    /// whether it may write the options of the command line, which a pytest older than 9.0 reads
    /// strict markers from
    writes_options: bool,
}

impl Registrations {
    fn unreadable() -> Self {
        Self {
            unreadable: true,
            ..Self::default()
        }
    }

    /// what `other` registers too
    fn add(&mut self, other: &Self) {
        self.unreadable |= other.unreadable;
        self.writes_options |= other.writes_options;
        if !other.markers.is_empty() {
            let mut markers = std::mem::take(&mut self.markers).into_vec();
            for marker in &other.markers {
                if !markers.contains(marker) {
                    markers.push(marker.clone());
                }
            }
            self.markers = markers.into_boxed_slice();
        }
    }

    fn register(&mut self, marker: RegisteredMarker) {
        if !self.markers.contains(&marker) {
            let mut markers = std::mem::take(&mut self.markers).into_vec();
            markers.push(marker);
            self.markers = markers.into_boxed_slice();
        }
    }
}

/// whether `file` is one of pytest's own modules, of `_pytest` or of `pytest`
pub(super) fn is_pytests_own(db: &dyn Db, file: ProgramFile<'_>) -> bool {
    file_to_module(db, file.resolver_file(db))
        .is_some_and(|module| matches!(module.name(db).first_component(), "_pytest" | "pytest"))
}

/// pytest's `Config`, as `file` resolves it
fn config_class<'db>(db: &'db dyn Db, file: ProgramFile<'db>) -> Option<ClassLiteral<'db>> {
    module_class(db, file, "_pytest.config", "Config")
}

/// whether a value of `ty` may be pytest's `Config`: a type the checker cannot see into, `object`
/// or a type variable may be one
pub(super) fn may_be_config<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
    config: Option<ClassLiteral<'db>>,
) -> bool {
    match ty {
        Type::Dynamic(_) | Type::Divergent(_) | Type::TypeVar(_) => true,
        Type::Union(union) => union
            .elements(db)
            .iter()
            .any(|element| may_be_config(db, env, *element, config)),
        Type::Intersection(intersection) => intersection
            .positive(db)
            .iter()
            .any(|element| may_be_config(db, env, *element, config)),
        ty => ty.nominal_class(db, env).is_some_and(|class| {
            class.is_object(db) || config.is_some_and(|config| is_instance_of(db, env, ty, config))
        }),
    }
}

/// what a value holds through which markers may be registered
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
enum Power {
    None,
    /// pytest's `Config`
    Config,
    /// pytest's plugin manager, which may load plugins and hands out the configuration
    Manager,
    /// pytest's `Parser`, which declares the options of the configuration
    Parser,
    /// the options of the command line, or its arguments
    Options,
}

impl Power {
    /// what one of two values holds: the stronger, the configuration over the rest
    fn or(self, other: Self) -> Self {
        match (self, other) {
            (Self::None, other) | (other, Self::None) => other,
            (first, second) if first == second => first,
            _ => Self::Config,
        }
    }
}

/// the methods of the plugin manager that only read what it holds (`PytestPluginManager`,
/// pluggy's `PluginManager`). `register` is read apart
const MANAGER_READS: [&str; 9] = [
    "unregister",
    "set_blocked",
    "is_blocked",
    "is_registered",
    "has_plugin",
    "hasplugin",
    "get_name",
    "get_canonical_name",
    "add_hookspecs",
];

/// the methods of the plugin manager that hand out the plugins it holds, the configuration among
/// them, registered as `pytestconfig`
const MANAGER_PLUGINS: [&str; 7] = [
    "get_plugins",
    "get_plugin",
    "getplugin",
    "list_name_plugin",
    "list_plugin_distinfo",
    "get_hookimpls",
    "get_hookcallers",
];

/// the parameters of pytest's hooks that hold the arguments of the command line, which a pytest
/// older than 9.0 reads strict markers from, by their hook (`_pytest.hookspec`)
const ARGUMENT_PARAMETERS: [(&str, &str); 3] = [
    ("pytest_load_initial_conftests", "args"),
    ("pytest_cmdline_parse", "args"),
    ("pytest_cmdline_preparse", "args"),
];

/// the builtins that only read what they are handed, and call none of its methods of the
/// project's
const READING_BUILTINS: [&str; 6] = [
    "isinstance",
    "issubclass",
    "id",
    "type",
    "hasattr",
    "callable",
];

/// the attributes of the configuration through which markers may be registered, or whether pytest
/// refuses an unregistered mark changed
const POWERFUL_ATTRIBUTES: [&str; 6] = [
    "addinivalue_line",
    "getini",
    "pluginmanager",
    "option",
    "known_args_namespace",
    "inicfg",
];

/// what a name a caller hands a function holds
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, get_size2::GetSize)]
enum Held {
    Config,
    Manager,
    Parser,
    Options,
}

impl Held {
    fn power(self) -> Power {
        match self {
            Self::Config => Power::Config,
            Self::Manager => Power::Manager,
            Self::Parser => Power::Parser,
            Self::Options => Power::Options,
        }
    }
}

/// a function a call may run, with how many of its parameters come before the arguments
enum Callee<'db> {
    Function(Definition<'db>, usize),
    /// constructing an instance of the class, through these `__new__` and `__init__` methods
    Constructor(ClassLiteral<'db>, Vec<Definition<'db>>),
}

/// the functions calling a value of `ty` runs: a function, a method, and the `__new__` and
/// `__init__` a class, or the class a `type[...]` declares, resolves. `None` for a value whose
/// call is not known, as a class whose metaclass is not the standard library's, or whose
/// constructor the checker makes up, as a dataclass's is, is not
fn callees<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> Option<Vec<Callee<'db>>> {
    match ty {
        Type::FunctionLiteral(function) => Some(vec![Callee::Function(function.definition(db), 0)]),
        Type::BoundMethod(method) => Some(vec![Callee::Function(
            method.function(db)?.definition(db),
            1,
        )]),
        Type::ClassLiteral(class) => Some(vec![constructor(db, env, class)?]),
        Type::SubclassOf(subclass_of) => match subclass_of.subclass_of() {
            SubclassOfInner::Class(class) => {
                Some(vec![constructor(db, env, class.class_literal(db))?])
            }
            _ => None,
        },
        Type::Union(union) => {
            let mut found = Vec::new();
            for element in union.elements(db) {
                found.extend(callees(db, env, *element)?);
            }
            Some(found)
        }
        _ => None,
    }
}

/// constructing an instance of `class` (see [`callees`])
fn constructor<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: ClassLiteral<'db>,
) -> Option<Callee<'db>> {
    match class.metaclass(db) {
        Type::ClassLiteral(metaclass) if is_standard_library(db, metaclass.program_file(db)) => {}
        _ => return None,
    }
    let mut functions = Vec::new();
    for name in ["__new__", "__init__"] {
        match class
            .class_member(db, env, name, MemberLookupPolicy::default())
            .place
        {
            Place::Defined(member) => match member.ty {
                Type::FunctionLiteral(function) => {
                    let definition = function.definition(db);
                    if !is_standard_library(db, definition.program_file(db)) {
                        functions.push(definition);
                    }
                }
                _ => return None,
            },
            Place::Undefined => {}
        }
    }
    Some(Callee::Constructor(class, functions))
}

/// the class a method `definition` defines is defined in, `None` for a function of no class
fn defining_class<'db>(db: &'db dyn Db, definition: Definition<'db>) -> Option<ClassLiteral<'db>> {
    let index = semantic_index(db, definition.program_file(db));
    let scope = index.scope(definition.file_scope(db));
    if scope.kind() != ScopeKind::Class {
        return None;
    }
    let class = scope.node().as_class()?;
    original_class_type(db, index.expect_single_definition(db, class))
}

/// the markers calling the function `function` defines registers, by every use of what holds the
/// configuration in its body (see the module docs). its parameters hold what the hook
/// specification `spec` says, and every parameter of a `hook` no specification is found for may
/// be the configuration. what a caller hands it is `held`: the parameters it hands the
/// configuration, the plugin manager, the parser or the options to
fn function_registrations<'db>(
    db: &'db dyn Db,
    function: Definition<'db>,
    spec: Option<Definition<'db>>,
    hook: bool,
    held: Box<[(Name, Held)]>,
) -> &'db Registrations {
    super::project::assert_outside_home("pytest::markers::function_registrations");
    function_registrations_query(db, function, spec, hook, held)
}

/// see [`function_registrations`]
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _, _, _, _| Registrations::default(),
    heap_size = ruff_memory_usage::heap_size,
)]
fn function_registrations_query<'db>(
    db: &'db dyn Db,
    function: Definition<'db>,
    spec: Option<Definition<'db>>,
    hook: bool,
    held: Box<[(Name, Held)]>,
) -> Registrations {
    let held = held.into_vec();
    let DefinitionKind::Function(node) = function.kind(db) else {
        return Registrations::unreadable();
    };
    if function.file(db).is_stub(db) {
        return Registrations::unreadable();
    }
    let file = function.program_file(db);
    let parsed = parsed_module(db, function.python_file(db)).load(db);
    let node = node.node(&parsed);
    let env = ProgramEnvironment::from_file(file);
    let config = config_class(db, file);
    let typing = HookTyping::new(db, function, node, spec);
    let mut found = Registrations::default();

    // pytest's own code registers markers only through the calls of its plugins' hooks
    if is_pytests_own(db, file) {
        let mut calls = OwnCalls {
            db,
            env: &env,
            typing: &typing,
            file: file.file(db),
            config,
            found: &mut found,
        };
        calls.visit_body(&node.body);
        return found;
    }

    let mut uses = Uses {
        db,
        env: env.clone(),
        typing,
        file: file.file(db),
        config,
        manager: module_class(db, file, "_pytest.config", "PytestPluginManager"),
        parser: module_class(db, file, "_pytest.config.argparsing", "Parser"),
        node: module_class(db, file, "_pytest.nodes", "Node"),
        function,
        scope: semantic_index(db, file)
            .node_scope(NodeWithScopeRef::Function(node))
            .to_scope_id(db, file),
        held: FxHashMap::default(),
        global_names: FxHashSet::default(),
        found: &mut found,
    };
    for (name, kind) in held {
        uses.held.insert(name, kind.power());
    }
    let receiver = match semantic_index(db, file)
        .scope(function.file_scope(db))
        .kind()
    {
        ScopeKind::Class => node
            .parameters
            .posonlyargs
            .iter()
            .chain(&node.parameters.args)
            .next()
            .map(|parameter| parameter.name().id.clone()),
        _ => None,
    };
    // a hook's parameters hold what pytest passes it
    if let Some(spec) = spec {
        let hook_name = node.name.as_str();
        for (name, ty) in specified_parameter_types(db, spec) {
            let power = if ARGUMENT_PARAMETERS.contains(&(hook_name, name.as_str())) {
                Power::Options
            } else {
                match uses.type_power(ty) {
                    Power::None if may_be_config(db, &uses.env, ty, uses.config) => Power::Config,
                    power => power,
                }
            };
            if power != Power::None {
                uses.held.insert(name, power);
            }
        }
    } else if hook {
        for parameter in &node.parameters {
            if Some(&parameter.name().id) != receiver.as_ref() {
                uses.held.insert(parameter.name().id.clone(), Power::Config);
            }
        }
    }
    let mut names = GlobalNames::default();
    names.visit_body(&node.body);
    uses.global_names = names.names;
    // the names the body binds to what holds the configuration hold it too
    loop {
        let before = uses.held.len();
        let mut aliases = Aliases { uses: &mut uses };
        aliases.visit_body(&node.body);
        if uses.held.len() == before {
            break;
        }
    }
    for default in node
        .parameters
        .iter_non_variadic_params()
        .filter_map(|parameter| parameter.default.as_deref())
    {
        uses.expr(default, false);
    }
    uses.body(&node.body);
    found
}

/// reads the registrations of a function of pytest's own: its calls of `addinivalue_line`
struct OwnCalls<'a, 'db> {
    db: &'db dyn Db,
    env: &'a ProgramEnvironment<'db>,
    typing: &'a HookTyping<'db>,
    file: File,
    config: Option<ClassLiteral<'db>>,
    found: &'a mut Registrations,
}

impl<'ast> Visitor<'ast> for OwnCalls<'_, '_> {
    fn visit_stmt(&mut self, statement: &'ast ast::Stmt) {
        // a nested function or class runs only where something calls it
        if !matches!(
            statement,
            ast::Stmt::FunctionDef(_) | ast::Stmt::ClassDef(_)
        ) {
            ruff_python_ast::visitor::walk_stmt(self, statement);
        }
    }

    fn visit_expr(&mut self, expression: &'ast ast::Expr) {
        if let ast::Expr::Call(call) = expression
            && let ast::Expr::Attribute(attribute) = call.func.as_ref()
            && attribute.attr.as_str() == "addinivalue_line"
            && may_be_config(
                self.db,
                self.env,
                self.typing.type_of(&attribute.value),
                self.config,
            )
        {
            registration(self.db, self.typing, self.file, call, self.found);
        }
        walk_expr(self, expression);
    }
}

/// reads `config.addinivalue_line(name, line)` into `found`
fn registration(
    db: &dyn Db,
    typing: &HookTyping<'_>,
    file: File,
    call: &ast::ExprCall,
    found: &mut Registrations,
) {
    let arguments = &call.arguments;
    if arguments.args.iter().any(ast::Expr::is_starred_expr)
        || arguments
            .keywords
            .iter()
            .any(|keyword| keyword.arg.is_none())
    {
        found.unreadable = true;
        return;
    }
    // a call missing either argument raises, and registers nothing
    let (Some(name), Some(line)) = (
        arguments.find_argument_value("name", 0),
        arguments.find_argument_value("line", 1),
    ) else {
        return;
    };
    let Some(name) = typing.type_of(name).as_string_literal() else {
        found.unreadable = true;
        return;
    };
    if name.value(db) != "markers" {
        return;
    }
    let Some(line) = typing.type_of(line).as_string_literal() else {
        found.unreadable = true;
        return;
    };
    found.register(RegisteredMarker::new(
        line.value(db),
        Some((file, call.range())),
    ));
}

/// the names a function declares `global` or `nonlocal`, a binding of which outlives the call
#[derive(Default)]
struct GlobalNames {
    names: FxHashSet<Name>,
}

impl<'ast> StatementVisitor<'ast> for GlobalNames {
    fn visit_stmt(&mut self, statement: &'ast ast::Stmt) {
        match statement {
            ast::Stmt::Global(global) => {
                self.names
                    .extend(global.names.iter().map(|name| name.id.clone()));
            }
            ast::Stmt::Nonlocal(nonlocal) => {
                self.names
                    .extend(nonlocal.names.iter().map(|name| name.id.clone()));
            }
            ast::Stmt::FunctionDef(_) | ast::Stmt::ClassDef(_) => {}
            _ => walk_stmt(self, statement),
        }
    }
}

/// adds the local names a body binds to what holds the configuration to what holds it
struct Aliases<'a, 'b, 'db> {
    uses: &'b mut Uses<'a, 'db>,
}

impl Aliases<'_, '_, '_> {
    fn bind(&mut self, target: &ast::Expr, power: Power) {
        let ast::Expr::Name(name) = target else {
            return;
        };
        if power == Power::None || self.uses.global_names.contains(&name.id) {
            return;
        }
        let held = self.uses.held.entry(name.id.clone()).or_insert(power);
        *held = held.or(power);
    }
}

impl<'ast> Visitor<'ast> for Aliases<'_, '_, '_> {
    fn visit_stmt(&mut self, statement: &'ast ast::Stmt) {
        match statement {
            ast::Stmt::FunctionDef(_) | ast::Stmt::ClassDef(_) => return,
            ast::Stmt::Assign(assign) => {
                let power = self.uses.power(&assign.value);
                for target in &assign.targets {
                    self.bind(target, power);
                }
            }
            ast::Stmt::AnnAssign(ast::StmtAnnAssign {
                target,
                value: Some(value),
                ..
            }) => {
                let power = self.uses.power(value);
                self.bind(target, power);
            }
            _ => {}
        }
        ruff_python_ast::visitor::walk_stmt(self, statement);
    }

    fn visit_expr(&mut self, expression: &'ast ast::Expr) {
        match expression {
            ast::Expr::Lambda(_) => return,
            ast::Expr::Named(named) => {
                let power = self.uses.power(&named.value);
                self.bind(&named.target, power);
            }
            _ => {}
        }
        walk_expr(self, expression);
    }
}

/// whether a nested function, class or lambda refers to what holds the configuration, which it
/// may then use when it runs, whoever calls it
struct Captures<'a, 'b, 'db> {
    uses: &'b Uses<'a, 'db>,
    captures: bool,
}

impl<'ast> Visitor<'ast> for Captures<'_, '_, '_> {
    fn visit_expr(&mut self, expression: &'ast ast::Expr) {
        match expression {
            ast::Expr::Name(name) if self.uses.held.contains_key(&name.id) => {
                self.captures = true;
            }
            _ => walk_expr(self, expression),
        }
    }
}

/// the direct sub-expressions of an expression
#[derive(Default)]
struct Children<'ast> {
    expressions: Vec<&'ast ast::Expr>,
}

impl<'ast> Visitor<'ast> for Children<'ast> {
    fn visit_expr(&mut self, expression: &'ast ast::Expr) {
        self.expressions.push(expression);
    }
}

/// the direct sub-expressions and sub-statements of a statement
#[derive(Default)]
struct StatementChildren<'ast> {
    expressions: Vec<&'ast ast::Expr>,
    statements: Vec<&'ast ast::Stmt>,
}

impl<'ast> Visitor<'ast> for StatementChildren<'ast> {
    fn visit_expr(&mut self, expression: &'ast ast::Expr) {
        self.expressions.push(expression);
    }

    fn visit_stmt(&mut self, statement: &'ast ast::Stmt) {
        self.statements.push(statement);
    }
}

/// reads every use of what holds the configuration in a function's body (see the module docs)
struct Uses<'a, 'db> {
    db: &'db dyn Db,
    env: ProgramEnvironment<'db>,
    typing: HookTyping<'db>,
    file: File,
    config: Option<ClassLiteral<'db>>,
    /// pytest's plugin manager
    manager: Option<ClassLiteral<'db>>,
    /// pytest's parser of the command line and the configuration
    parser: Option<ClassLiteral<'db>>,
    /// pytest's collection node, whose `ihook` calls pytest's hooks
    node: Option<ClassLiteral<'db>>,
    /// the function read, and the scope of its body
    function: Definition<'db>,
    scope: ScopeId<'db>,
    /// the names that hold the configuration, or what may register markers through it
    held: FxHashMap<Name, Power>,
    global_names: FxHashSet<Name>,
    found: &'a mut Registrations,
}

impl Uses<'_, '_> {
    fn is_instance(&self, ty: Type<'_>, class: Option<ClassLiteral<'_>>) -> bool {
        class.is_some_and(|class| is_instance_of(self.db, &self.env, ty, class))
    }

    /// what a value of `ty` holds
    fn type_power(&self, ty: Type<'_>) -> Power {
        match ty {
            Type::Union(union) => union
                .elements(self.db)
                .iter()
                .fold(Power::None, |power, element| {
                    power.or(self.type_power(*element))
                }),
            Type::Intersection(intersection) => intersection
                .positive(self.db)
                .iter()
                .fold(Power::None, |power, element| {
                    power.or(self.type_power(*element))
                }),
            ty if self.is_instance(ty, self.config) => Power::Config,
            ty if self.is_instance(ty, self.manager) => Power::Manager,
            ty if self.is_instance(ty, self.parser) => Power::Parser,
            _ => Power::None,
        }
    }

    /// what the value of `expression` holds
    fn power(&self, expression: &ast::Expr) -> Power {
        match expression {
            ast::Expr::Name(name) if let Some(power) = self.held.get(&name.id) => *power,
            ast::Expr::Attribute(attribute) => {
                match (self.power(&attribute.value), attribute.attr.as_str()) {
                    (Power::Config, "pluginmanager") => Power::Manager,
                    (Power::Config, "option" | "known_args_namespace") => Power::Options,
                    _ => self.type_power(self.typing.type_of(expression)),
                }
            }
            ast::Expr::Call(call) => {
                // the plugin manager hands out the plugins it holds, the configuration among
                // them, but for one it is asked for by another name
                if let ast::Expr::Attribute(attribute) = call.func.as_ref()
                    && self.power(&attribute.value) == Power::Manager
                    && MANAGER_PLUGINS.contains(&attribute.attr.as_str())
                {
                    let named_otherwise =
                        matches!(attribute.attr.as_str(), "get_plugin" | "getplugin")
                            && call
                                .arguments
                                .find_argument_value("name", 0)
                                .and_then(|name| self.typing.type_of(name).as_string_literal())
                                .is_some_and(|name| name.value(self.db) != "pytestconfig");
                    if !named_otherwise {
                        return Power::Config;
                    }
                }
                self.type_power(self.typing.type_of(expression))
            }
            ast::Expr::If(if_expression) => self
                .power(&if_expression.body)
                .or(self.power(&if_expression.orelse)),
            ast::Expr::BoolOp(operation) => operation
                .values
                .iter()
                .fold(Power::None, |power, value| power.or(self.power(value))),
            ast::Expr::Named(named) => self.power(&named.value),
            ast::Expr::Name(_) | ast::Expr::Subscript(_) => {
                self.type_power(self.typing.type_of(expression))
            }
            _ => Power::None,
        }
    }

    /// a use of what holds `power` whose effect is not read
    fn escape(&mut self, power: Power) {
        match power {
            Power::None => {}
            Power::Options => self.found.writes_options = true,
            Power::Config | Power::Manager | Power::Parser => self.found.unreadable = true,
        }
    }

    /// reads `expression`, whose value its parent uses in a way that is read where `read` says
    fn expr(&mut self, expression: &ast::Expr, read: bool) {
        if !read {
            let power = self.power(expression);
            self.escape(power);
        }
        match expression {
            ast::Expr::Call(call) => self.call(call),
            ast::Expr::Attribute(attribute) => {
                let base = self.power(&attribute.value);
                let name = attribute.attr.as_str();
                // a bound method of the configuration used as a value, its calls being read in
                // `call`, and its private state, `config._inicache` or `config._parser`
                if base == Power::Config
                    && (matches!(name, "addinivalue_line" | "getini" | "inicfg")
                        || name.starts_with('_'))
                {
                    self.escape(Power::Config);
                }
                // the state of `pytest.mark`, whose `_markers` it checks a mark's name against
                if name.starts_with('_')
                    && is_mark_generator(self.db, &self.env, self.typing.type_of(&attribute.value))
                {
                    self.escape(Power::Config);
                }
                // a method of the plugin manager or of the parser used as a value, its calls being
                // read in `call`
                if matches!(base, Power::Manager | Power::Parser)
                    && matches!(self.typing.type_of(expression), Type::BoundMethod(_))
                {
                    self.escape(base);
                }
                self.expr(&attribute.value, true);
            }
            ast::Expr::If(if_expression) => {
                self.expr(&if_expression.test, true);
                self.expr(&if_expression.body, read);
                self.expr(&if_expression.orelse, read);
            }
            ast::Expr::BoolOp(operation) => {
                for value in &operation.values {
                    self.expr(value, read);
                }
            }
            ast::Expr::Named(named) => self.expr(&named.value, read),
            ast::Expr::Compare(compare) => {
                for operand in &compare.operands {
                    self.expr(operand, true);
                }
            }
            ast::Expr::UnaryOp(operation) if operation.op == ast::UnaryOp::Not => {
                self.expr(&operation.operand, true);
            }
            ast::Expr::Lambda(lambda) => {
                if let Some(parameters) = &lambda.parameters {
                    for default in parameters
                        .iter_non_variadic_params()
                        .filter_map(|parameter| parameter.default.as_deref())
                    {
                        self.expr(default, false);
                    }
                }
                let mut captures = Captures {
                    uses: self,
                    captures: false,
                };
                captures.visit_expr(&lambda.body);
                if captures.captures {
                    self.escape(Power::Config);
                }
            }
            ast::Expr::Name(_) => {}
            expression => {
                let mut children = Children::default();
                walk_expr(&mut children, expression);
                for child in children.expressions {
                    self.expr(child, false);
                }
            }
        }
    }

    fn arguments_of(call: &ast::ExprCall) -> impl Iterator<Item = &ast::Expr> {
        call.arguments
            .args
            .iter()
            .chain(call.arguments.keywords.iter().map(|keyword| &keyword.value))
    }

    /// the literal value of the argument of the parameter `name` at `position` of `call`, `None`
    /// when it is not one or a `*` or `**` argument may give it
    fn literal_argument(
        &self,
        call: &ast::ExprCall,
        name: &str,
        position: usize,
    ) -> Option<String> {
        if call.arguments.args.iter().any(ast::Expr::is_starred_expr)
            || call
                .arguments
                .keywords
                .iter()
                .any(|keyword| keyword.arg.is_none())
        {
            return None;
        }
        call.arguments
            .find_argument_value(name, position)
            .and_then(|value| self.typing.type_of(value).as_string_literal())
            .map(|value| value.value(self.db).to_owned())
    }

    fn call(&mut self, call: &ast::ExprCall) {
        let read_arguments = |uses: &mut Self| {
            for argument in Self::arguments_of(call) {
                uses.expr(argument, true);
            }
        };
        if let ast::Expr::Attribute(attribute) = call.func.as_ref() {
            let base = self.power(&attribute.value);
            let name = attribute.attr.as_str();
            if name == "addinivalue_line"
                && (base == Power::Config
                    || may_be_config(
                        self.db,
                        &self.env,
                        self.typing.type_of(&attribute.value),
                        self.config,
                    ))
            {
                self.expr(&attribute.value, true);
                registration(self.db, &self.typing, self.file, call, self.found);
                read_arguments(self);
                return;
            }
            match base {
                Power::Config => {
                    self.expr(&attribute.value, true);
                    // the list of `markers` is pytest's own, which registers what it holds, and
                    // so is its private state
                    let refused = name.starts_with('_')
                        || name == "inicfg"
                        || (name == "getini"
                            && self
                                .literal_argument(call, "name", 0)
                                .is_none_or(|option| option == "markers"));
                    if refused {
                        self.escape(Power::Config);
                    }
                    read_arguments(self);
                    return;
                }
                Power::Manager => {
                    self.expr(&attribute.value, true);
                    if name == "register" {
                        self.registered_plugin(call);
                    } else if !MANAGER_READS.contains(&name) && !MANAGER_PLUGINS.contains(&name) {
                        self.escape(Power::Manager);
                    }
                    read_arguments(self);
                    return;
                }
                Power::Parser => {
                    self.expr(&attribute.value, true);
                    // an option of the configuration it declares holds its default until the
                    // configuration gives it a value, which `markers` adds its lines to
                    if name == "addini"
                        && self
                            .literal_argument(call, "name", 0)
                            .is_none_or(|option| option == "markers")
                    {
                        self.escape(Power::Parser);
                    }
                    read_arguments(self);
                    return;
                }
                Power::Options => {
                    self.expr(&attribute.value, true);
                    self.escape(Power::Options);
                    read_arguments(self);
                    return;
                }
                Power::None => {}
            }
        }
        self.expr(&call.func, false);
        if Self::arguments_of(call).any(|argument| self.power(argument) != Power::None) {
            self.handing(call);
        }
        read_arguments(self);
    }

    /// reads `pluginmanager.register(plugin)`: an instance of a class the call constructs, or a
    /// name every binding of which in the body constructs one, registers the hooks of that class,
    /// which are read. any other plugin, an instance a function returns among them, which may be
    /// of a subclass, may register any
    fn registered_plugin(&mut self, call: &ast::ExprCall) {
        let constructed = |expression: &ast::Expr| match expression {
            ast::Expr::Call(construction) => match self.typing.type_of(&construction.func) {
                Type::ClassLiteral(class) => Some(class),
                _ => None,
            },
            _ => None,
        };
        let classes: Option<Vec<ClassLiteral<'_>>> =
            match call.arguments.find_argument_value("plugin", 0) {
                Some(ast::Expr::Name(name)) => {
                    let parsed =
                        parsed_module(self.db, self.function.python_file(self.db)).load(self.db);
                    let definitions =
                        super::marks::statically_reaching_definitions(self.db, self.scope, name);
                    if definitions.is_empty() {
                        None
                    } else {
                        definitions
                            .iter()
                            .map(|definition| match definition.kind(self.db) {
                                DefinitionKind::Assignment(assignment)
                                    if assignment.unpack().is_none() =>
                                {
                                    constructed(assignment.value(&parsed))
                                }
                                _ => None,
                            })
                            .collect()
                    }
                }
                Some(expression) => constructed(expression).map(|class| vec![class]),
                None => None,
            };
        match classes {
            Some(classes) => {
                for class in classes {
                    let registrations = class_registrations(self.db, class);
                    self.found.add(registrations);
                }
            }
            None => self.found.unreadable = true,
        }
    }

    /// whether `call` calls a hook of pytest's plugin manager: an attribute of the `hook` of the
    /// configuration or of the plugin manager, or of the `ihook` of a collection node
    fn calls_pytests_hook(&self, call: &ast::ExprCall) -> bool {
        let ast::Expr::Attribute(hook) = call.func.as_ref() else {
            return false;
        };
        let ast::Expr::Attribute(relay) = hook.value.as_ref() else {
            return false;
        };
        match relay.attr.as_str() {
            "hook" => matches!(self.power(&relay.value), Power::Config | Power::Manager),
            "ihook" => self.is_instance(self.typing.type_of(&relay.value), self.node),
            _ => false,
        }
    }

    /// reads a call that hands what holds the configuration to what it calls
    fn handing(&mut self, call: &ast::ExprCall) {
        // a hook pytest's plugin manager calls is one of the hooks read
        if self.calls_pytests_hook(call) {
            return;
        }
        let callee = self.typing.type_of(&call.func);
        let strongest = Self::arguments_of(call).fold(Power::None, |power, argument| {
            power.or(self.power(argument))
        });
        let Some(callees) = callees(self.db, &self.env, callee) else {
            self.escape(strongest);
            return;
        };
        for callee in callees {
            let (functions, receivers) = match callee {
                Callee::Function(function, receivers) => (vec![function], receivers),
                Callee::Constructor(class, functions) => {
                    let file = class.program_file(self.db);
                    if is_pytests_own(self.db, file) {
                        continue;
                    }
                    if is_standard_library(self.db, file) {
                        self.escape(strongest);
                        return;
                    }
                    (functions, 1)
                }
            };
            for function in functions {
                let file = function.program_file(self.db);
                if is_pytests_own(self.db, file) {
                    // a method of pytest's called on what it is handed, such as
                    // `pytest.Config.addinivalue_line(config, ...)`, is a use of it that is not
                    // read
                    if receivers == 0 && defining_class(self.db, function).is_some() {
                        self.escape(strongest);
                        return;
                    }
                    continue;
                }
                if is_standard_library(self.db, file) {
                    if !self.reading_builtin(function, call) {
                        self.escape(strongest);
                        return;
                    }
                    continue;
                }
                let Some(held) = self.handed_parameters(function, receivers, call) else {
                    self.escape(strongest);
                    return;
                };
                let registrations =
                    function_registrations(self.db, function, None, false, held.into_boxed_slice());
                self.found.add(registrations);
            }
        }
    }

    /// whether `function`, a builtin `call` calls, only reads what it is handed: one of
    /// [`READING_BUILTINS`], or `getattr` given a literal name of an attribute other than those
    /// through which markers may be registered
    fn reading_builtin(&self, function: Definition<'_>, call: &ast::ExprCall) -> bool {
        let Some(name) = function.place(self.db).as_symbol().map(|symbol| {
            place_table(self.db, function.scope(self.db))
                .symbol(symbol)
                .name()
                .clone()
        }) else {
            return false;
        };
        let builtins = file_to_module(
            self.db,
            function.program_file(self.db).resolver_file(self.db),
        )
        .is_some_and(|module| module.name(self.db).as_str() == "builtins");
        if !builtins {
            return false;
        }
        if READING_BUILTINS.contains(&name.as_str()) {
            return true;
        }
        name.as_str() == "getattr"
            && call.arguments.args.get(1).is_some_and(|attribute| {
                self.typing
                    .type_of(attribute)
                    .as_string_literal()
                    .is_some_and(|attribute| {
                        let attribute = attribute.value(self.db);
                        !POWERFUL_ATTRIBUTES.contains(&attribute) && !attribute.starts_with('_')
                    })
            })
    }

    /// the parameters of the function `function` defines that `call` hands the configuration, the
    /// plugin manager, the parser or the options to, past its first `receivers`, `None` when they
    /// are not known
    fn handed_parameters(
        &self,
        function: Definition<'_>,
        receivers: usize,
        call: &ast::ExprCall,
    ) -> Option<Vec<(Name, Held)>> {
        let DefinitionKind::Function(node) = function.kind(self.db) else {
            return None;
        };
        let parsed = parsed_module(self.db, function.python_file(self.db)).load(self.db);
        let parameters = &node.node(&parsed).parameters;
        let positional: Vec<&Name> = parameters
            .posonlyargs
            .iter()
            .chain(&parameters.args)
            .map(|parameter| &parameter.name().id)
            .collect();
        let mut held = Vec::new();
        let kind = |power: Power| match power {
            Power::None => None,
            Power::Config => Some(Held::Config),
            Power::Manager => Some(Held::Manager),
            Power::Parser => Some(Held::Parser),
            Power::Options => Some(Held::Options),
        };
        for (index, argument) in call.arguments.args.iter().enumerate() {
            let Some(kind) = kind(self.power(argument)) else {
                continue;
            };
            if argument.is_starred_expr() {
                return None;
            }
            let name = match positional.get(index + receivers) {
                Some(name) => (*name).clone(),
                None => parameters.vararg.as_ref()?.name.id.clone(),
            };
            held.push((name, kind));
        }
        for keyword in &call.arguments.keywords {
            let Some(kind) = kind(self.power(&keyword.value)) else {
                continue;
            };
            let name = keyword.arg.as_ref()?;
            let named = parameters
                .iter_non_variadic_params()
                .any(|parameter| parameter.name().id == name.id);
            let name = if named {
                name.id.clone()
            } else {
                parameters.kwarg.as_ref()?.name.id.clone()
            };
            held.push((name, kind));
        }
        Some(held)
    }

    /// reads a write of `power` to `target`
    fn assign(&mut self, target: &ast::Expr, power: Power) {
        match target {
            ast::Expr::Name(name) => {
                if self.global_names.contains(&name.id) {
                    self.escape(power);
                }
            }
            ast::Expr::Attribute(attribute) => {
                match self.power(&attribute.value) {
                    Power::Config => {
                        // an attribute pytest's `Config` does not have changes nothing pytest
                        // reads
                        let has = self.config.is_some_and(|config| {
                            !config
                                .to_non_generic_instance(self.db, &self.env)
                                .member(self.db, &self.env, attribute.attr.as_str())
                                .place
                                .is_undefined()
                        });
                        if has || attribute.attr.starts_with('_') {
                            self.escape(Power::Config);
                        }
                    }
                    Power::Options => {
                        if matches!(attribute.attr.as_str(), "strict_markers" | "strict") {
                            self.escape(Power::Options);
                        }
                    }
                    power => self.escape(power),
                }
                // what holds the configuration stored in an object, its own receiver's
                // included, may be used by any code that reaches the object
                self.escape(power);
                self.expr(&attribute.value, true);
            }
            ast::Expr::Tuple(ast::ExprTuple { elts, .. })
            | ast::Expr::List(ast::ExprList { elts, .. }) => {
                self.escape(power);
                for element in elts {
                    self.assign(element, Power::None);
                }
            }
            ast::Expr::Starred(starred) => {
                self.escape(power);
                self.assign(&starred.value, Power::None);
            }
            target => {
                self.escape(power);
                self.expr(target, false);
            }
        }
    }

    fn body(&mut self, statements: &[ast::Stmt]) {
        for statement in statements {
            self.stmt(statement);
        }
    }

    fn stmt(&mut self, statement: &ast::Stmt) {
        match statement {
            ast::Stmt::Expr(expression) => self.expr(&expression.value, true),
            ast::Stmt::Assign(assign) => {
                let power = self.power(&assign.value);
                for target in &assign.targets {
                    self.assign(target, power);
                }
                self.expr(&assign.value, true);
            }
            ast::Stmt::AnnAssign(assign) => {
                if let Some(value) = &assign.value {
                    let power = self.power(value);
                    self.assign(&assign.target, power);
                    self.expr(value, true);
                }
            }
            ast::Stmt::AugAssign(assign) => {
                self.expr(&assign.target, false);
                self.expr(&assign.value, false);
            }
            ast::Stmt::Delete(delete) => {
                for target in &delete.targets {
                    self.expr(target, true);
                }
            }
            ast::Stmt::If(node) => {
                self.expr(&node.test, true);
                self.body(&node.body);
                for clause in &node.elif_else_clauses {
                    if let Some(test) = &clause.test {
                        self.expr(test, true);
                    }
                    self.body(&clause.body);
                }
            }
            ast::Stmt::While(node) => {
                self.expr(&node.test, true);
                self.body(&node.body);
                self.body(&node.orelse);
            }
            ast::Stmt::For(node) => {
                self.expr(&node.iter, false);
                self.assign(&node.target, Power::None);
                self.body(&node.body);
                self.body(&node.orelse);
            }
            ast::Stmt::Assert(node) => {
                self.expr(&node.test, true);
                if let Some(message) = &node.msg {
                    self.expr(message, false);
                }
            }
            ast::Stmt::Try(node) => {
                self.body(&node.body);
                for handler in &node.handlers {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    if let Some(kind) = &handler.type_ {
                        self.expr(kind, false);
                    }
                    self.body(&handler.body);
                }
                self.body(&node.orelse);
                self.body(&node.finalbody);
            }
            ast::Stmt::FunctionDef(function) => {
                for decorator in &function.decorator_list {
                    self.expr(&decorator.expression, false);
                }
                for default in function
                    .parameters
                    .iter_non_variadic_params()
                    .filter_map(|parameter| parameter.default.as_deref())
                {
                    self.expr(default, false);
                }
                self.captured(&function.body);
            }
            ast::Stmt::ClassDef(class) => {
                for decorator in &class.decorator_list {
                    self.expr(&decorator.expression, false);
                }
                if let Some(arguments) = &class.arguments {
                    for argument in arguments
                        .args
                        .iter()
                        .chain(arguments.keywords.iter().map(|keyword| &keyword.value))
                    {
                        self.expr(argument, false);
                    }
                }
                self.captured(&class.body);
            }
            ast::Stmt::Global(_)
            | ast::Stmt::Nonlocal(_)
            | ast::Stmt::Import(_)
            | ast::Stmt::ImportFrom(_)
            | ast::Stmt::Pass(_)
            | ast::Stmt::Break(_)
            | ast::Stmt::Continue(_) => {}
            statement => {
                let mut children = StatementChildren::default();
                ruff_python_ast::visitor::walk_stmt(&mut children, statement);
                for expression in children.expressions {
                    self.expr(expression, false);
                }
                for statement in children.statements {
                    self.stmt(statement);
                }
            }
        }
    }

    /// reads a nested function's or class's body, which may use what holds the configuration
    /// whenever it runs
    fn captured(&mut self, body: &[ast::Stmt]) {
        let mut captures = Captures {
            uses: self,
            captures: false,
        };
        for statement in body {
            captures.visit_stmt(statement);
        }
        if captures.captures {
            self.escape(Power::Config);
        }
    }
}

/// whether pytest takes the attribute `name` of a plugin for a hook: one whose name starts with
/// `pytest_`, which `PytestPluginManager.parse_hookimpl_opts` requires, but for `pytest_plugins`,
/// which names the plugins the module registers
pub(super) fn is_hook_name(name: &str) -> bool {
    name.starts_with("pytest_") && name != "pytest_plugins"
}

/// the modules of hook specifications the plugins of `program` add, through a
/// `pluginmanager.add_hookspecs(module)` of their `pytest_addhooks`, as pytest-xdist adds its
/// own hooks': those of every installed plugin and `conftest.py` of the project
fn added_hookspecs<'db>(db: &'db dyn Db, program: Program<'db>) -> &'db [ProgramFile<'db>] {
    super::project::assert_outside_home("pytest::markers::added_hookspecs");
    added_hookspecs_query(db, program)
}

/// see [`added_hookspecs`]
#[salsa::tracked(returns(deref), heap_size = ruff_memory_usage::heap_size)]
fn added_hookspecs_query<'db>(db: &'db dyn Db, program: Program<'db>) -> Box<[ProgramFile<'db>]> {
    let mut plugins: Vec<ProgramFile<'db>> = installed_plugins(db, program).files(db).collect();
    plugins.extend(
        project_conftests(db, program)
            .into_iter()
            .flatten()
            .copied(),
    );
    let mut found: Vec<ProgramFile<'db>> = Vec::new();
    for plugin in plugins {
        let Some(hooks) = module_hook_definitions(db, plugin, "pytest_addhooks") else {
            continue;
        };
        for hook in hooks {
            let DefinitionKind::Function(node) = hook.kind(db) else {
                continue;
            };
            let file = hook.program_file(db);
            let parsed = parsed_module(db, hook.python_file(db)).load(db);
            let node = node.node(&parsed);
            let scope = semantic_index(db, file)
                .node_scope(NodeWithScopeRef::Function(node))
                .to_scope_id(db, file);
            let mut calls = SpecCalls::default();
            calls.visit_body(&node.body);
            for argument in calls.arguments {
                for value in resolved_values(db, scope, argument, &mut FxHashSet::default()) {
                    let Resolved::Module(name, importing) = value else {
                        continue;
                    };
                    let importing_file =
                        ImportingFile::File(importing.file(db), importing.resolver_environment(db));
                    if let Some(module) =
                        resolve_module(db, importing_file, &name).and_then(|module| module.file(db))
                    {
                        let module = ProgramFile::new(db, module, program);
                        if !found.contains(&module) {
                            found.push(module);
                        }
                    }
                }
            }
        }
    }
    found.into_boxed_slice()
}

/// the arguments of the `add_hookspecs` calls of a body
#[derive(Default)]
struct SpecCalls<'ast> {
    arguments: Vec<&'ast ast::Expr>,
}

impl<'ast> Visitor<'ast> for SpecCalls<'ast> {
    fn visit_expr(&mut self, expression: &'ast ast::Expr) {
        if let ast::Expr::Call(call) = expression
            && let ast::Expr::Attribute(attribute) = call.func.as_ref()
            && attribute.attr.as_str() == "add_hookspecs"
            && let Some(argument) = call.arguments.args.first()
        {
            self.arguments.push(argument);
        }
        walk_expr(self, expression);
    }
}

/// the function the hook `hook` is specified by, as the session of `file` resolves it: pytest's
/// own specification, or one a plugin adds
fn hook_spec<'db>(db: &'db dyn Db, file: ProgramFile<'db>, hook: &str) -> Option<Definition<'db>> {
    hook_specification(db, file, hook).or_else(|| {
        added_hookspecs(db, file.program(db))
            .iter()
            .find_map(|specs| {
                end_of_scope_definition(db, *specs, hook)
                    .filter(|spec| matches!(spec.kind(db), DefinitionKind::Function(_)))
            })
    })
}

/// the markers the hooks `definitions` bind register, each read as the hook `spec` specifies
fn hooks_registrations<'db>(
    db: &'db dyn Db,
    definitions: Vec<Definition<'db>>,
    spec: Option<Definition<'db>>,
    found: &mut Registrations,
) {
    let mut visited = FxHashSet::default();
    for definition in definitions {
        for value in definition_values(db, definition, &mut visited) {
            match value {
                Resolved::Definition(definition)
                    if matches!(definition.kind(db), DefinitionKind::Function(_)) =>
                {
                    found.add(function_registrations(
                        db,
                        definition,
                        spec,
                        true,
                        Box::default(),
                    ));
                }
                Resolved::Definition(_) | Resolved::Module(..) => found.unreadable = true,
            }
        }
    }
}

/// the markers the hooks of the plugin module `file` register
fn module_registrations<'db>(db: &'db dyn Db, file: ProgramFile<'db>) -> &'db Registrations {
    super::project::assert_outside_home("pytest::markers::module_registrations");
    module_registrations_query(db, file)
}

/// see [`module_registrations`]
#[salsa::tracked(returns(ref), heap_size = ruff_memory_usage::heap_size)]
fn module_registrations_query<'db>(db: &'db dyn Db, file: ProgramFile<'db>) -> Registrations {
    let mut found = Registrations::default();
    let table = place_table(db, global_scope(db, file));
    for symbol in table.symbols() {
        let name = symbol.name();
        if !is_hook_name(name) || !symbol.is_bound() {
            continue;
        }
        let Some(definitions) = module_hook_definitions(db, file, name) else {
            return Registrations::unreadable();
        };
        hooks_registrations(db, definitions, hook_spec(db, file, name), &mut found);
    }
    let specnamed: Vec<Definition<'db>> = specnamed_hooks(db, file).implementing_any().collect();
    hooks_registrations(db, specnamed, None, &mut found);
    found
}

/// the markers the hooks of the plugin class `class` register, a class or an instance of one
fn class_registrations<'db>(db: &'db dyn Db, class: ClassLiteral<'db>) -> &'db Registrations {
    super::project::assert_outside_home("pytest::markers::class_registrations");
    class_registrations_query(db, class)
}

/// see [`class_registrations`]
#[salsa::tracked(returns(ref), heap_size = ruff_memory_usage::heap_size)]
fn class_registrations_query<'db>(db: &'db dyn Db, class: ClassLiteral<'db>) -> Registrations {
    let mut found = Registrations::default();
    let mut names: Vec<Name> = Vec::new();
    for base in class.iter_mro(db) {
        let base = match base {
            ClassBase::Class(base) if base.is_object(db) => continue,
            ClassBase::Class(base) => base,
            ClassBase::Protocol | ClassBase::Generic | ClassBase::TypedDict(_) => continue,
            ClassBase::Any | ClassBase::Dynamic(_) | ClassBase::Divergent(_) => {
                return Registrations::unreadable();
            }
        };
        let Some((base, _)) = base.static_class_literal_and_specialization(db) else {
            return Registrations::unreadable();
        };
        for symbol in place_table(db, base.body_scope(db)).symbols() {
            if is_hook_name(symbol.name()) && symbol.is_bound() && !names.contains(symbol.name()) {
                names.push(symbol.name().clone());
            }
        }
    }
    // pytest takes an attribute of the instance for a hook too, as it takes its attributes by
    // their names
    for base in class.iter_mro(db) {
        let Some((base, _)) = base
            .into_class()
            .and_then(|base| base.static_class_literal_and_specialization(db))
        else {
            continue;
        };
        let body = base.body_scope(db);
        let body_file = base.program_file(db);
        let index = semantic_index(db, body_file);
        for (_, bindings) in use_def_map(db, body).all_end_of_scope_symbol_bindings() {
            for binding in bindings {
                let DefinitionState::Defined(definition) = binding.binding else {
                    continue;
                };
                let DefinitionKind::Function(function) = definition.kind(db) else {
                    continue;
                };
                let parsed = parsed_module(db, definition.python_file(db)).load(db);
                let scope = index
                    .node_scope(NodeWithScopeRef::Function(function.node(&parsed)))
                    .to_scope_id(db, body_file);
                if place_table(db, scope)
                    .defined_instance_attribute_names()
                    .any(is_hook_name)
                {
                    return Registrations::unreadable();
                }
            }
        }
    }
    let file = class.program_file(db);
    for name in names {
        let Some(definitions) = class_hook_definitions(db, class, &name) else {
            return Registrations::unreadable();
        };
        hooks_registrations(db, definitions, hook_spec(db, file, &name), &mut found);
    }
    found
}

/// the markers the hooks of `scope` register
fn scope_registrations<'db>(db: &'db dyn Db, scope: PluginScope<'db>) -> &'db Registrations {
    match scope {
        PluginScope::Module(file) => module_registrations(db, file),
        PluginScope::Class(class) => class_registrations(db, class),
    }
}

/// the markers a test module's sessions may register, and whether they may register others
#[derive(Debug, Default, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct MarkerRegistry<'db> {
    /// every marker any run may register before it imports the module, each with every
    /// registration of it
    markers: Box<[RegisteredMarker]>,
    /// the markers a run of the module itself registers
    offered: Box<[RegisteredMarker]>,
    /// whether a run may register markers that are not read
    open: bool,
    /// whether a run may write the options of the command line
    writes_options: bool,
    /// the `conftest.py` files and plugins a run may load, with those they register as pytest
    /// runs
    scopes: Box<[PluginScope<'db>]>,
}

impl MarkerRegistry<'_> {
    /// the markers a run of the module itself registers, each with every registration of it
    pub(super) fn offered(&self) -> &[RegisteredMarker] {
        &self.offered
    }

    /// whether no run registers a marker of `name`, which is certain only where every
    /// registration is read
    fn is_unregistered(&self, name: &str) -> bool {
        !self.open && !self.markers.iter().any(|marker| marker.name == name)
    }
}

/// the markers the lines of the configuration of `session` register, `None` when they are not
/// known
fn configured_markers(
    session: &super::plugins::SessionPlugins<'_>,
    applies_overrides: bool,
) -> Option<Vec<RegisteredMarker>> {
    let marks = session.marks()?;
    let lines = marks.options.lines(applies_overrides)?;
    Some(
        lines
            .iter()
            .map(|line| RegisteredMarker::new(&line.text, marks.file.zip(line.range)))
            .collect(),
    )
}

/// the markers the sessions that may run `module` register: pytest's own, those of the lines of
/// the `markers` option of their configuration, and those the hooks of every plugin and
/// `conftest.py` they load register, `conftest.py` files of the project they do not load among
/// them, and apart from those the markers a run of the module itself registers (see the module
/// docs)
pub(super) fn marker_registry<'db>(
    db: &'db dyn Db,
    module: ProgramFile<'db>,
) -> &'db MarkerRegistry<'db> {
    super::project::assert_outside_home("pytest::markers::marker_registry");
    marker_registry_query(db, module)
}

/// see [`marker_registry`]
#[salsa::tracked(returns(ref), heap_size = ruff_memory_usage::heap_size)]
fn marker_registry_query<'db>(db: &'db dyn Db, module: ProgramFile<'db>) -> MarkerRegistry<'db> {
    let program = module.program(db);
    let version = installed_pytest_version(db, program);
    let applies_overrides = version.is_some_and(|version| version.is_at_least(9, 1));
    let manager = module_class(db, module, "_pytest.config", "PytestPluginManager");
    let sessions = session_plugins(db, module);

    // the plugins and `conftest.py` files of a session, with the plugin manager, which registers
    // itself as a plugin
    let session_scopes = |session: &super::plugins::SessionPlugins<'db>| {
        let mut scopes: Vec<PluginScope<'db>> = Vec::new();
        for scope in session.groups().flatten().copied().chain(
            session
                .conftests()
                .iter()
                .map(|file| PluginScope::Module(*file)),
        ) {
            if !scopes.contains(&scope) {
                scopes.push(scope);
            }
        }
        if let Some(manager) = manager {
            scopes.push(PluginScope::Class(manager));
        }
        scopes
    };

    let mut offered = Registrations::default();
    if let Some(nearest) = sessions.first() {
        if let Some(markers) = configured_markers(nearest, applies_overrides) {
            for marker in markers {
                offered.register(marker);
            }
        }
        for scope in with_registered(db, session_scopes(nearest)).unwrap_or_default() {
            offered.add(scope_registrations(db, scope));
        }
    }

    let mut found = Registrations {
        unreadable: version.is_none(),
        ..Registrations::default()
    };
    let mut scopes: Vec<PluginScope<'db>> = Vec::new();
    for session in sessions {
        found.unreadable |= session.plugins_unread();
        match configured_markers(session, applies_overrides) {
            Some(markers) => {
                for marker in markers {
                    found.register(marker);
                }
            }
            None => found.unreadable = true,
        }
        for scope in session_scopes(session) {
            if !scopes.contains(&scope) {
                scopes.push(scope);
            }
        }
    }
    match project_conftests(db, program) {
        Some(conftests) => {
            for conftest in conftests {
                let scope = PluginScope::Module(*conftest);
                if !scopes.contains(&scope) {
                    scopes.push(scope);
                }
            }
        }
        None => found.unreadable = true,
    }
    // a `--confcutdir` of `addopts` may have pytest load `conftest.py` files above the
    // configuration's directory, outside the project
    if sessions.iter().any(|session| {
        session
            .marks()
            .is_some_and(|marks| marks.options.confcutdir)
    }) {
        found.unreadable = true;
    }
    // the state of `pytest.mark` code writes registers what it holds, whoever writes it
    if project_modules(db, program)
        .is_none_or(|mut modules| modules.any(|module| *touches_generator_state(db, module)))
        || scopes.iter().any(|scope| match scope {
            PluginScope::Module(file) => *touches_generator_state(db, *file),
            PluginScope::Class(class) => *touches_generator_state(db, class.program_file(db)),
        })
    {
        found.unreadable = true;
    }
    match with_registered(db, scopes) {
        Some(registered) => {
            for scope in &registered {
                found.add(scope_registrations(db, *scope));
            }
            scopes = registered;
        }
        None => {
            found.unreadable = true;
            scopes = Vec::new();
        }
    }
    MarkerRegistry {
        markers: found.markers,
        offered: offered.markers,
        open: found.unreadable,
        writes_options: found.writes_options,
        scopes: scopes.into_boxed_slice(),
    }
}

/// the `conftest.py` files of the project, any of which a run may load, `None` where the project's
/// files are not known
fn project_conftests<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
) -> Option<&'db [ProgramFile<'db>]> {
    super::project::assert_outside_home("pytest::markers::project_conftests");
    project_conftests_query(db, program).as_deref()
}

/// see [`project_conftests`]
#[salsa::tracked(returns(ref), heap_size = ruff_memory_usage::heap_size)]
fn project_conftests_query<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
) -> Option<Box<[ProgramFile<'db>]>> {
    Some(
        project_modules(db, program)?
            .filter(|module| is_conftest(db, *module))
            .collect(),
    )
}

/// whether `file` is a `conftest.py`, or a `conftest.by`
fn is_conftest(db: &dyn Db, file: ProgramFile<'_>) -> bool {
    file.file(db)
        .path(db)
        .as_system_path()
        .is_some_and(|path| path.file_stem() == Some("conftest"))
}

/// whether a module of the project other than a `conftest.py` names plugins in its
/// `pytest_plugins`, which pytest registers as it imports the module, and which then register
/// their markers for the modules it collects after it. `None` where the project's files are not
/// known
fn project_names_plugins<'db>(db: &'db dyn Db, program: Program<'db>) -> Option<bool> {
    super::project::assert_outside_home("pytest::markers::project_names_plugins");
    *project_names_plugins_query(db, program)
}

/// see [`project_names_plugins`]
#[salsa::tracked(heap_size = ruff_memory_usage::heap_size)]
fn project_names_plugins_query<'db>(db: &'db dyn Db, program: Program<'db>) -> Option<bool> {
    Some(
        project_modules(db, program)?
            .any(|module| !is_conftest(db, module) && binds_symbol(db, module, "pytest_plugins")),
    )
}

/// a mark a test module makes as it is imported, which pytest may refuse by its name
pub(super) struct MadeMark {
    pub(super) name: Name,
    /// where the name is written
    pub(super) range: TextRange,
    /// whether importing the module certainly makes it
    pub(super) certain: bool,
}

/// the misspellings of `parametrize` pytest refuses whatever its options say
const PARAMETRIZE_MISSPELLINGS: [&str; 3] = ["parameterize", "parametrise", "parameterise"];

/// why pytest refuses the mark `name` as the test module `module` is imported, in every session
/// that may run it, as the first of them refuses it, `None` when one may not refuse it
pub(super) fn refusal<'db>(
    db: &'db dyn Db,
    module: ProgramFile<'db>,
    name: &str,
) -> Option<String> {
    if name.starts_with('_') {
        return Some("a mark's name cannot start with `_`".to_owned());
    }
    let version = installed_pytest_version(db, module.program(db))?;
    let since_9 = version.is_at_least(9, 0);
    let applies_overrides = version.is_at_least(9, 1);
    let misspelled = PARAMETRIZE_MISSPELLINGS.contains(&name);
    let mut first: Option<String> = None;
    for session in session_plugins(db, module) {
        // the configuration only an earlier pytest finds, past native toml configuration
        if since_9 && session.is_before_pytest_9() {
            continue;
        }
        // a session whose configuring pytest-asyncio may abort imports no test module
        if session.asyncio_aborts() {
            return None;
        }
        let marks = session.marks()?;
        let strictness = marks.options.strictness(since_9, applies_overrides);
        // from 9.0 a misspelling is refused before strict markers are checked
        let message = if let MarkStrictness::Strict(option) = strictness
            && !(since_9 && misspelled)
        {
            format!("`{name}` is not a registered marker, which `{option}` refuses")
        } else if misspelled {
            format!(
                "`{name}` is not a registered marker, and pytest takes it for a misspelling of \
                 `parametrize`"
            )
        } else {
            return None;
        };
        first.get_or_insert(message);
    }
    let registry = marker_registry(db, module);
    if !registry.is_unregistered(name) {
        return None;
    }
    // before 9.0 strict markers are options of the command line, which a hook may write
    if !since_9 && !misspelled && registry.writes_options {
        return None;
    }
    // the markers a module other than a `conftest.py` registers as it is imported are not read,
    // and pytest may import such a module before this one
    if project_names_plugins(db, module.program(db)) != Some(false) {
        return None;
    }
    first
}

/// whether pytest certainly imports `module` once it is configured: no module pytest may import
/// before it is, a plugin of its sessions, a `conftest.py` of the project or a package that holds
/// one, or a module of the project any of these imports, maybe through others, is `module` or
/// imports it, nor may any of these import a module by a name only known as it runs
pub(super) fn imported_once_configured<'db>(db: &'db dyn Db, module: ProgramFile<'db>) -> bool {
    let program = module.program(db);
    let Some(project) = project_modules(db, program) else {
        return false;
    };
    let project: FxHashSet<File> = project.map(|file| file.file(db)).collect();
    let registry = marker_registry(db, module);
    let mut early: Vec<ProgramFile<'db>> = registry
        .scopes
        .iter()
        .filter_map(|scope| match scope {
            PluginScope::Module(file) => Some(*file),
            PluginScope::Class(_) => None,
        })
        .collect();
    for conftest in project_conftests(db, program).into_iter().flatten() {
        early.push(*conftest);
        // importing a `conftest.py` of a package imports the packages it is in
        let Some(path) = conftest.file(db).path(db).as_system_path() else {
            continue;
        };
        for directory in path.ancestors().skip(1) {
            let Ok(init) = ruff_db::files::system_path_to_file(db, directory.join("__init__.py"))
            else {
                break;
            };
            early.push(ProgramFile::new(db, init, program));
        }
    }
    let mut index = 0;
    while let Some(early_module) = early.get(index).copied() {
        index += 1;
        if early_module == module {
            return false;
        }
        if !project.contains(&early_module.file(db)) {
            // an installed plugin is read for the modules of the project it imports
            for imported in module_index(db, early_module).imports() {
                if project.contains(imported) {
                    let imported = ProgramFile::new(db, *imported, program);
                    if !early.contains(&imported) {
                        early.push(imported);
                    }
                }
            }
            continue;
        }
        if *may_import_by_name(db, early_module) || *has_unresolved_import(db, early_module) {
            return false;
        }
        for imported in module_index(db, early_module).imports() {
            if project.contains(imported) {
                let imported = ProgramFile::new(db, *imported, program);
                if !early.contains(&imported) {
                    early.push(imported);
                }
            }
        }
    }
    true
}

/// the functions of the standard library and of pytest that import a module by a name only known
/// as they run, by their module and name
const IMPORTING_FUNCTIONS: [(&str, &str); 9] = [
    ("importlib", "import_module"),
    ("importlib", "__import__"),
    ("importlib", "reload"),
    ("importlib.util", "module_from_spec"),
    ("runpy", "run_module"),
    ("runpy", "run_path"),
    ("pkgutil", "walk_packages"),
    ("_pytest.outcomes", "importorskip"),
    ("_pytest.pathlib", "import_path"),
];

/// the builtins that import or run code by a name or text only known as they run
const IMPORTING_BUILTINS: [&str; 3] = ["__import__", "exec", "eval"];

/// whether `file` may import a module by a name only known as it runs: a call, anywhere in it,
/// of one of [`IMPORTING_FUNCTIONS`] or of one of [`IMPORTING_BUILTINS`] where no binding hides it
#[salsa::tracked(heap_size = ruff_memory_usage::heap_size)]
fn may_import_by_name<'db>(db: &'db dyn Db, file: ProgramFile<'db>) -> bool {
    struct Calls<'db> {
        db: &'db dyn Db,
        scopes: Vec<ScopeId<'db>>,
        file: ProgramFile<'db>,
        index: &'db SemanticIndex<'db>,
        found: bool,
    }

    impl<'ast> Visitor<'ast> for Calls<'_> {
        fn visit_stmt(&mut self, statement: &'ast ast::Stmt) {
            if let ast::Stmt::FunctionDef(function) = statement {
                for decorator in &function.decorator_list {
                    self.visit_expr(&decorator.expression);
                }
                let scope = self
                    .index
                    .node_scope(NodeWithScopeRef::Function(function))
                    .to_scope_id(self.db, self.file);
                self.scopes.push(scope);
                self.visit_body(&function.body);
                self.scopes.pop();
                return;
            }
            if let ast::Stmt::ClassDef(class) = statement {
                for decorator in &class.decorator_list {
                    self.visit_expr(&decorator.expression);
                }
                let scope = self
                    .index
                    .node_scope(NodeWithScopeRef::Class(class))
                    .to_scope_id(self.db, self.file);
                self.scopes.push(scope);
                self.visit_body(&class.body);
                self.scopes.pop();
                return;
            }
            ruff_python_ast::visitor::walk_stmt(self, statement);
        }

        fn visit_expr(&mut self, expression: &'ast ast::Expr) {
            if let ast::Expr::Call(call) = expression
                && let Some(scope) = self.scopes.last().copied()
            {
                let mut visited = FxHashSet::default();
                let values = resolved_values(self.db, scope, &call.func, &mut visited);
                let builtin = values.is_empty()
                    && matches!(call.func.as_ref(), ast::Expr::Name(name)
                        if IMPORTING_BUILTINS.contains(&name.id.as_str())
                            && super::marks::statically_reaching_definitions(self.db, scope, name).is_empty());
                let importing = values.iter().any(|value| match value {
                    Resolved::Definition(definition) => {
                        let Some(symbol) = definition.place(self.db).as_symbol() else {
                            return false;
                        };
                        let name = place_table(self.db, definition.scope(self.db))
                            .symbol(symbol)
                            .name()
                            .clone();
                        file_to_module(
                            self.db,
                            definition.program_file(self.db).resolver_file(self.db),
                        )
                        .is_some_and(|module| {
                            IMPORTING_FUNCTIONS.iter().any(|(module_name, function)| {
                                module.name(self.db).as_str() == *module_name
                                    && name.as_str() == *function
                            })
                        })
                    }
                    Resolved::Module(..) => false,
                });
                if builtin || importing {
                    self.found = true;
                }
            }
            walk_expr(self, expression);
        }
    }

    let _home = super::project::HomeComputation::enter("pytest::markers::may_import_by_name");
    let parsed = parsed_module(db, file.python_file(db)).load(db);
    let index = semantic_index(db, file);
    let mut calls = Calls {
        db,
        scopes: vec![global_scope(db, file)],
        file,
        index,
        found: false,
    };
    calls.visit_body(parsed.suite());
    calls.found
}

/// whether `file` may not import what one of its imports names: the module, or a module it
/// imports from, does not resolve, so that what it imports is not known
#[salsa::tracked(heap_size = ruff_memory_usage::heap_size)]
fn has_unresolved_import<'db>(db: &'db dyn Db, file: ProgramFile<'db>) -> bool {
    struct Imports<'db> {
        db: &'db dyn Db,
        importing: ImportingFile<'db>,
        unresolved: bool,
    }

    impl<'ast> StatementVisitor<'ast> for Imports<'_> {
        fn visit_stmt(&mut self, statement: &'ast ast::Stmt) {
            match statement {
                ast::Stmt::Import(import) => {
                    for alias in &import.names {
                        let resolves = ty_module_resolver::ModuleName::new(&alias.name.id)
                            .and_then(|name| resolve_module(self.db, self.importing, &name))
                            .is_some();
                        self.unresolved |= !resolves;
                    }
                }
                ast::Stmt::ImportFrom(import) => {
                    let resolves = ty_module_resolver::ModuleName::from_import_statement(
                        self.db,
                        self.importing,
                        import,
                    )
                    .ok()
                    .and_then(|name| resolve_module(self.db, self.importing, &name))
                    .is_some();
                    self.unresolved |= !resolves;
                }
                _ => walk_stmt(self, statement),
            }
        }
    }

    let _home = super::project::HomeComputation::enter("pytest::markers::has_unresolved_import");
    let parsed = parsed_module(db, file.python_file(db)).load(db);
    let mut imports = Imports {
        db,
        importing: ImportingFile::File(file.file(db), file.resolver_environment(db)),
        unresolved: false,
    };
    imports.visit_body(parsed.suite());
    imports.unresolved
}

/// whether `file` uses the private state of pytest's `pytest.mark` anywhere: a private attribute
/// it has itself, as `pytest.mark._markers`, which `MarkGenerator` checks a mark's name against,
/// read through what the names it is spelled with resolve to. a private name it does not have is
/// a mark it refuses
#[salsa::tracked(heap_size = ruff_memory_usage::heap_size)]
fn touches_generator_state<'db>(db: &'db dyn Db, file: ProgramFile<'db>) -> bool {
    struct Attributes<'db> {
        db: &'db dyn Db,
        env: ProgramEnvironment<'db>,
        scopes: Vec<ScopeId<'db>>,
        file: ProgramFile<'db>,
        index: &'db SemanticIndex<'db>,
        found: bool,
    }

    impl<'ast> Visitor<'ast> for Attributes<'_> {
        fn visit_stmt(&mut self, statement: &'ast ast::Stmt) {
            let scope = match statement {
                ast::Stmt::FunctionDef(function) => {
                    for decorator in &function.decorator_list {
                        self.visit_expr(&decorator.expression);
                    }
                    Some((
                        self.index.node_scope(NodeWithScopeRef::Function(function)),
                        &function.body,
                    ))
                }
                ast::Stmt::ClassDef(class) => {
                    for decorator in &class.decorator_list {
                        self.visit_expr(&decorator.expression);
                    }
                    Some((
                        self.index.node_scope(NodeWithScopeRef::Class(class)),
                        &class.body,
                    ))
                }
                _ => None,
            };
            if let Some((scope, body)) = scope {
                self.scopes.push(scope.to_scope_id(self.db, self.file));
                self.visit_body(body);
                self.scopes.pop();
                return;
            }
            ruff_python_ast::visitor::walk_stmt(self, statement);
        }

        fn visit_expr(&mut self, expression: &'ast ast::Expr) {
            if let ast::Expr::Attribute(attribute) = expression
                && attribute.attr.starts_with('_')
                && let Some(scope) = self.scopes.last().copied()
            {
                let mut visited = FxHashSet::default();
                let generator = resolved_values(self.db, scope, &attribute.value, &mut visited)
                    .iter()
                    .any(|value| match value {
                        Resolved::Definition(definition) => {
                            let generator = crate::types::binding_type(self.db, *definition);
                            is_pytests_own(self.db, definition.program_file(self.db))
                                && is_mark_generator(self.db, &self.env, generator)
                                && is_generator_attribute(
                                    self.db,
                                    &self.env,
                                    generator,
                                    &attribute.attr,
                                )
                        }
                        Resolved::Module(..) => false,
                    });
                self.found |= generator;
            }
            walk_expr(self, expression);
        }
    }

    let _home = super::project::HomeComputation::enter("pytest::markers::touches_generator_state");
    // pytest's own code keeps that state as it is modelled
    if is_pytests_own(db, file) {
        return false;
    }
    let parsed = parsed_module(db, file.python_file(db)).load(db);
    let mut attributes = Attributes {
        db,
        env: ProgramEnvironment::from_file(file),
        scopes: vec![global_scope(db, file)],
        file,
        index: semantic_index(db, file),
        found: false,
    };
    attributes.visit_body(parsed.suite());
    attributes.found
}

/// whether `name` is an attribute an instance of `MarkGenerator` has itself, rather than one
/// `__getattr__` makes a mark of
fn is_generator_attribute<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    generator: Type<'db>,
    name: &str,
) -> bool {
    !generator
        .member_lookup_with_policy(
            db,
            env,
            &Name::new(name),
            MemberLookupPolicy::NO_GETATTR_LOOKUP,
        )
        .place
        .is_undefined()
}

/// whether `expression`, written in `scope`, is pytest's own `MarkGenerator`, `pytest.mark`, which
/// pytest configures, rather than one code of the project makes: every value it resolves to is
/// bound by pytest's own modules
fn is_pytests_generator<'db>(db: &'db dyn Db, scope: ScopeId<'db>, expression: &ast::Expr) -> bool {
    let values = resolved_values(db, scope, expression, &mut FxHashSet::default());
    !values.is_empty()
        && values.iter().all(|value| match value {
            Resolved::Module(module, _) => {
                matches!(module.first_component(), "pytest" | "_pytest")
            }
            Resolved::Definition(definition) => is_pytests_own(db, definition.program_file(db)),
        })
}

/// a statement of a module or class body whose expressions run as it does
enum Evaluated<'a> {
    /// a `def`: its decorators and the defaults of its parameters
    Function(&'a ast::StmtFunctionDef),
    /// a `class`: its decorators, bases and keywords
    Class(&'a ast::StmtClassDef),
    /// an assignment, by its first target and its value
    Assignment(&'a ast::Expr, &'a ast::Expr),
}

/// finds the statements of a module and of the class bodies in it whose expressions run as they
/// do, each with whether importing the module certainly runs it: whether no compound statement
/// other than a `class` holds it
struct EvaluatedStatements<'a> {
    certain: bool,
    found: Vec<(Evaluated<'a>, bool)>,
}

impl<'a> StatementVisitor<'a> for EvaluatedStatements<'a> {
    fn visit_stmt(&mut self, statement: &'a ast::Stmt) {
        match statement {
            ast::Stmt::FunctionDef(function) => {
                self.found
                    .push((Evaluated::Function(function), self.certain));
            }
            ast::Stmt::ClassDef(class) => {
                self.found.push((Evaluated::Class(class), self.certain));
                walk_stmt(self, statement);
            }
            ast::Stmt::Assign(assign) => {
                if let Some(target) = assign.targets.first() {
                    self.found
                        .push((Evaluated::Assignment(target, &assign.value), self.certain));
                }
            }
            ast::Stmt::AnnAssign(ast::StmtAnnAssign {
                target,
                value: Some(value),
                ..
            }) => {
                self.found
                    .push((Evaluated::Assignment(target, value), self.certain));
            }
            _ => {
                let certain = std::mem::replace(&mut self.certain, false);
                walk_stmt(self, statement);
                self.certain = certain;
            }
        }
    }
}

/// the attributes evaluating `expression` certainly reads, if it is evaluated at all: those of its
/// parts, but for what a conditional expression past its test, a boolean operator past its first
/// operand, a comprehension past its first iterable or a lambda may not evaluate
fn evaluated_attributes<'a>(expression: &'a ast::Expr, found: &mut Vec<&'a ast::ExprAttribute>) {
    match expression {
        ast::Expr::Attribute(attribute) => {
            found.push(attribute);
            evaluated_attributes(&attribute.value, found);
        }
        ast::Expr::Call(call) => {
            evaluated_attributes(&call.func, found);
            for argument in &call.arguments.args {
                evaluated_attributes(argument, found);
            }
            for keyword in &call.arguments.keywords {
                evaluated_attributes(&keyword.value, found);
            }
        }
        ast::Expr::List(ast::ExprList { elts, .. })
        | ast::Expr::Tuple(ast::ExprTuple { elts, .. })
        | ast::Expr::Set(ast::ExprSet { elts, .. }) => {
            for element in elts {
                evaluated_attributes(element, found);
            }
        }
        ast::Expr::Dict(dict) => {
            for item in &dict.items {
                if let Some(key) = &item.key {
                    evaluated_attributes(key, found);
                }
                evaluated_attributes(&item.value, found);
            }
        }
        ast::Expr::Starred(starred) => evaluated_attributes(&starred.value, found),
        ast::Expr::Named(named) => evaluated_attributes(&named.value, found),
        ast::Expr::Subscript(subscript) => {
            evaluated_attributes(&subscript.value, found);
            evaluated_attributes(&subscript.slice, found);
        }
        ast::Expr::BinOp(operation) => {
            evaluated_attributes(&operation.left, found);
            evaluated_attributes(&operation.right, found);
        }
        ast::Expr::UnaryOp(operation) => evaluated_attributes(&operation.operand, found),
        ast::Expr::If(if_expression) => evaluated_attributes(&if_expression.test, found),
        ast::Expr::BoolOp(operation) => {
            if let Some(first) = operation.values.first() {
                evaluated_attributes(first, found);
            }
        }
        ast::Expr::ListComp(ast::ExprListComp { generators, .. })
        | ast::Expr::SetComp(ast::ExprSetComp { generators, .. })
        | ast::Expr::Generator(ast::ExprGenerator { generators, .. }) => {
            if let Some(first) = generators.first() {
                evaluated_attributes(&first.iter, found);
            }
        }
        ast::Expr::DictComp(ast::ExprDictComp { generators, .. }) => {
            if let Some(first) = generators.first() {
                evaluated_attributes(&first.iter, found);
            }
        }
        _ => {}
    }
}

/// the marks importing `module` makes by their names (see [`MadeMark`]): an attribute of an
/// instance of `MarkGenerator` it does not have itself, read in the decorators of a `def` or
/// `class` statement, the defaults of a function's parameters, the bases and keywords of a class,
/// and the value of an assignment, of the module or of a class body in it. an expression
/// statement is not read, as no definition types it
pub(super) fn made_marks<'db>(db: &'db dyn Db, module: ProgramFile<'db>) -> Vec<MadeMark> {
    let parsed = parsed_module(db, module.python_file(db)).load(db);
    let mut statements = EvaluatedStatements {
        certain: true,
        found: Vec::new(),
    };
    statements.visit_body(parsed.suite());
    let index = semantic_index(db, module);
    let env = ProgramEnvironment::from_file(module);
    let mut made = Vec::new();
    for (statement, certain) in statements.found {
        let mut expressions: Vec<&ast::Expr> = Vec::new();
        let definition = match statement {
            Evaluated::Function(function) => {
                expressions.extend(
                    function
                        .decorator_list
                        .iter()
                        .map(|decorator| &decorator.expression),
                );
                expressions.extend(
                    function
                        .parameters
                        .iter_non_variadic_params()
                        .filter_map(|parameter| parameter.default.as_deref()),
                );
                Some(index.expect_single_definition(db, function))
            }
            Evaluated::Class(class) => {
                expressions.extend(
                    class
                        .decorator_list
                        .iter()
                        .map(|decorator| &decorator.expression),
                );
                if let Some(arguments) = &class.arguments {
                    expressions.extend(arguments.args.iter());
                    expressions.extend(arguments.keywords.iter().map(|keyword| &keyword.value));
                }
                Some(index.expect_single_definition(db, class))
            }
            Evaluated::Assignment(target, value) => {
                expressions.push(value);
                assignment_definition(db, index, target)
            }
        };
        let Some(definition) = definition else {
            continue;
        };
        let mut attributes = Vec::new();
        for expression in expressions {
            evaluated_attributes(expression, &mut attributes);
        }
        for attribute in attributes {
            let generator = super::decorator_expression_type(db, definition, &attribute.value);
            // a `MarkGenerator` code of the project makes has no configuration to check marks
            // against
            if !is_mark_generator(db, &env, generator)
                || is_generator_attribute(db, &env, generator, attribute.attr.as_str())
                || !is_pytests_generator(db, definition.scope(db), &attribute.value)
            {
                continue;
            }
            made.push(MadeMark {
                name: attribute.attr.id.clone(),
                range: attribute.attr.range(),
                certain,
            });
        }
    }
    made
}

/// the definition the statement binding `target` makes of the first name it binds
fn assignment_definition<'db>(
    db: &'db dyn Db,
    index: &SemanticIndex<'db>,
    target: &ast::Expr,
) -> Option<Definition<'db>> {
    match target {
        ast::Expr::Tuple(ast::ExprTuple { elts, .. })
        | ast::Expr::List(ast::ExprList { elts, .. }) => elts
            .iter()
            .find_map(|element| assignment_definition(db, index, element)),
        ast::Expr::Starred(starred) => assignment_definition(db, index, &starred.value),
        ast::Expr::Name(_) => index
            .try_definitions(db, ast::AnyNodeRef::from(target))
            .and_then(|definitions| definitions.first().copied()),
        _ => None,
    }
}
