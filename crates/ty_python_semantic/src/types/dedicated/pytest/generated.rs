//! the arguments a `pytest_generate_tests` hook may supply without a fixture
//!
//! `Metafunc.parametrize` gives each name it parametrizes directly a fixture definition of its
//! own (`DirectParamFixtureDef`), so a test may receive an argument no fixture provides. a name it
//! parametrizes indirectly, as `indirect=True` makes every name, gets none: pytest still looks it
//! up among the fixtures, and fails the test when none is found
//!
//! so a hook supplies the names its `metafunc.parametrize(...)` calls parametrize directly, as long
//! as nothing else can reach `metafunc`. reading `metafunc.fixturenames` reaches a list of names,
//! which supplies nothing. any other use of `metafunc` (passing it on, aliasing it, storing it or
//! reading another attribute of it) and any use of `locals`, `vars`, `eval` or `exec`, which reach
//! it without naming it, may parametrize through it, and leaves the hook able to supply any name.
//! the test's function, class and module, which `metafunc` holds, reach the marks pytest applies to
//! the test through their `pytestmark`, which a hook may change before pytest applies them (see
//! [`hook_reaches_test_marks`])
//!
//! reading `metafunc.definition` or `metafunc.config`, and passing what they hold on, supplies
//! nothing: what a hook writes through either is ignored, by decision, but for the marks of the
//! test's item `metafunc.definition` reaches, which a hook may change before pytest applies them.
//! one that only reads a mark other than `parametrize` off it by name, or its name, changes none. through private api the
//! test's item can add to its fixture table (`_fixtureinfo.name2fixturedefs`) and the configuration
//! can register a plugin (`pluginmanager.register`), and neither write is read
//!
//! `metafunc.fixturenames` is the list of names pytest checks a `parametrize` mark against, and a
//! hook runs before pytest applies the marks, so a name a hook adds to it may be parametrized. a hook
//! adds what it passes to the list's `append`, `insert` or `extend`. a name it spells, or the
//! `__name__` of a function its module declares, is read; anything else, and any other way the list
//! is reached than testing a name's membership or iterating it, may add any name

use ruff_db::parsed::parsed_module;
use ruff_python_ast::name::Name;
use ruff_python_ast::visitor::{Visitor, walk_comprehension, walk_expr, walk_stmt};
use ruff_python_ast::{self as ast};
use ty_module_resolver::file_to_module;
use ty_python_core::ProgramFile;
use ty_python_core::definition::{Definition, DefinitionKind};

use ty_python_core::scope::{NodeWithScopeRef, ScopeId};
use ty_python_core::symbol::Symbol;
use ty_python_core::{global_scope, place_table, semantic_index, use_def_map};

use super::fixtures::is_unresolved_import;
use super::parametrize_names;
use crate::Db;
use crate::place::definitions::{DefinitionResolution, definitions_for_module_global};
use crate::types::infer::function_known_decorators;
use crate::types::{ClassBase, ClassLiteral, ProgramEnvironment, Type, may_exist_at_runtime};

/// the name pytest and pluggy call the hook by
pub(super) const GENERATE_TESTS_HOOK: &str = "pytest_generate_tests";

/// the argument pluggy passes the hook, by the name of its parameter
const METAFUNC: &str = "metafunc";

/// the attributes of `metafunc` a hook may read, and pass on, without supplying a name (see the
/// module docs)
const SUPPLYING_NOTHING: [&str; 3] = ["fixturenames", "definition", "config"];

/// the names a `pytest_generate_tests` hook may add to `metafunc.fixturenames`
#[derive(Debug, Clone, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(super) enum AddedFixtureNames {
    /// only these
    Names(Box<[Name]>),
    /// any name
    Any,
}

/// what the bindings of one `pytest_generate_tests` hook may do
#[derive(Debug, Clone, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct HookEffects {
    /// the names they may supply arguments for
    arguments: GeneratedArguments,
    /// the names they may add to `metafunc.fixturenames`
    pub(super) added: AddedFixtureNames,
    /// whether they may reach the test's item, `metafunc.definition`, or the marks of its function,
    /// class or module, through which they may change its marks, or the values written in them,
    /// before pytest applies them
    reaches_definition: bool,
}

impl HookEffects {
    fn none() -> Self {
        Self {
            arguments: GeneratedArguments::Names(Box::default()),
            added: AddedFixtureNames::Names(Box::default()),
            reaches_definition: false,
        }
    }

    fn any() -> Self {
        Self {
            arguments: GeneratedArguments::Any,
            added: AddedFixtureNames::Any,
            reaches_definition: true,
        }
    }

    /// whether they may reach the test's item, and change its marks
    pub(super) fn may_reach_definition(&self) -> bool {
        self.reaches_definition
    }

    /// what either these or `other` may do
    fn union(self, other: Self) -> Self {
        Self {
            arguments: match (self.arguments, other.arguments) {
                (GeneratedArguments::Names(first), GeneratedArguments::Names(second)) => {
                    GeneratedArguments::Names(merge(first, second))
                }
                _ => GeneratedArguments::Any,
            },
            added: match (self.added, other.added) {
                (AddedFixtureNames::Names(first), AddedFixtureNames::Names(second)) => {
                    AddedFixtureNames::Names(merge(first, second))
                }
                _ => AddedFixtureNames::Any,
            },
            reaches_definition: self.reaches_definition || other.reaches_definition,
        }
    }
}

fn merge(first: Box<[Name]>, second: Box<[Name]>) -> Box<[Name]> {
    let mut names = first.into_vec();
    for name in second {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names.into_boxed_slice()
}

/// the names a `pytest_generate_tests` hook may give a test an argument for without a fixture
#[derive(Debug, Clone, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(super) enum GeneratedArguments {
    /// only these
    Names(Box<[Name]>),
    /// any name
    Any,
}

impl GeneratedArguments {
    pub(super) fn may_supply(&self, name: &str) -> bool {
        match self {
            Self::Names(names) => names.iter().any(|supplied| supplied == name),
            Self::Any => true,
        }
    }
}

/// the arguments the `pytest_generate_tests` hook `file` binds at module level may supply, or
/// `None` when it binds none
///
/// a binding that is not a function, such as an imported hook, may supply any
#[salsa::tracked(returns(ref), heap_size = ruff_memory_usage::heap_size)]
pub(super) fn module_generated_arguments<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
) -> Option<GeneratedArguments> {
    let _home =
        super::project::HomeComputation::enter("pytest::generated::module_generated_arguments");
    module_hook_effects(db, file)
        .as_ref()
        .map(|effects| effects.arguments.clone())
}

/// what the `pytest_generate_tests` hook `file` binds at module level, or registers under that name
/// through `hookimpl(specname=...)`, may do, or `None` when it binds none
#[salsa::tracked(returns(ref), heap_size = ruff_memory_usage::heap_size)]
pub(super) fn module_hook_effects<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
) -> Option<HookEffects> {
    let _home = super::project::HomeComputation::enter("pytest::generated::module_hook_effects");
    let binds = super::plugins::binds_symbol(db, file, GENERATE_TESTS_HOOK);
    let specnamed = super::plugins::specnamed_hooks(db, file);
    if !binds && specnamed.implementing(GENERATE_TESTS_HOOK).next().is_none() {
        return None;
    }
    let mut effects = HookEffects::none();
    if binds {
        let Some(resolution) = definitions_for_module_global(db, file, GENERATE_TESTS_HOOK) else {
            return Some(HookEffects::any());
        };
        for &definition in resolution.definitions() {
            if !may_exist_at_runtime(db, definition) {
                continue;
            }
            effects = effects.union(hook_effects(db, definition));
        }
    }
    // a function a `hookimpl(specname=...)` decorator registers under the hook
    for definition in specnamed.implementing(GENERATE_TESTS_HOOK) {
        effects = effects.union(hook_effects(db, definition));
    }
    Some(effects)
}

/// the arguments the `pytest_generate_tests` method of `class` may supply to the tests collected
/// from it, or `None` when it has none
pub(super) fn class_generated_arguments<'db>(
    db: &'db dyn Db,
    class: ClassLiteral<'db>,
) -> Option<GeneratedArguments> {
    class_hook_effects(db, class).map(|effects| effects.arguments)
}

/// what the `pytest_generate_tests` method of `class` may do to the tests collected from it, or
/// `None` when it has none
///
/// pytest calls it on an instance of the class, so it is the first one the class's hierarchy binds,
/// and a base that is not statically known may bind it
pub(super) fn class_hook_effects<'db>(
    db: &'db dyn Db,
    class: ClassLiteral<'db>,
) -> Option<HookEffects> {
    for base in class.iter_mro(db) {
        let base = match base {
            ClassBase::Class(base) if base.is_object(db) => continue,
            ClassBase::Class(base) => base,
            ClassBase::Protocol | ClassBase::Generic | ClassBase::TypedDict(_) => continue,
            ClassBase::Any | ClassBase::Dynamic(_) | ClassBase::Divergent(_) => {
                return Some(HookEffects::any());
            }
        };
        let Some((base, _)) = base.static_class_literal_and_specialization(db) else {
            return Some(HookEffects::any());
        };
        let body = base.body_scope(db);
        let table = place_table(db, body);
        let Some(symbol) = table
            .symbol_id(GENERATE_TESTS_HOOK)
            .filter(|symbol| table.symbol(*symbol).is_bound())
        else {
            continue;
        };
        let resolution = DefinitionResolution::from_bindings(
            db,
            use_def_map(db, body).end_of_scope_symbol_bindings(symbol),
        );
        let mut effects = HookEffects::none();
        for &definition in resolution.definitions() {
            effects = effects.union(hook_effects(db, definition));
        }
        return Some(effects);
    }
    None
}

/// what one binding of the hook may do. an import that fails binds nothing, and any other binding
/// that is not a function may do anything
fn hook_effects<'db>(db: &'db dyn Db, definition: Definition<'db>) -> HookEffects {
    if is_unresolved_import(db, definition) {
        return HookEffects::none();
    }
    let DefinitionKind::Function(function) = definition.kind(db) else {
        return HookEffects::any();
    };
    let module = parsed_module(db, definition.python_file(db)).load(db);
    let function = function.node(&module);

    // a decorator may put anything in the function's place. pluggy's `HookimplMarker`, which
    // `pytest.hookimpl` is, returns the function itself, unless it is given a function to mark
    // first
    let decorators = function_known_decorators(db, definition);
    let environment = ProgramEnvironment::from_definition(definition);
    let marks_hook = |decorator: &ast::Decorator| {
        let callee = match &decorator.expression {
            ast::Expr::Call(call) if call.arguments.args.is_empty() => {
                if call
                    .arguments
                    .keywords
                    .iter()
                    .any(|keyword| keyword.arg.as_ref().is_none_or(|arg| arg == "function"))
                {
                    return false;
                }
                call.func.as_ref()
            }
            ast::Expr::Call(_) => return false,
            expression => expression,
        };
        let Some(Type::NominalInstance(instance)) = decorators.expression_type(callee) else {
            return false;
        };
        let class = instance.class(db, &environment).class_literal(db);
        class.name(db) == "HookimplMarker"
            && file_to_module(db, class.program_file(db).resolver_file(db))
                .is_some_and(|module| module.name(db).first_component() == "pluggy")
    };
    if !function.decorator_list.iter().all(marks_hook) {
        return HookEffects::any();
    }

    // pluggy passes `metafunc` to the parameter of that name; a variadic one may take it too
    let parameters = &function.parameters;
    if parameters.vararg.is_some() || parameters.kwarg.is_some() {
        return HookEffects::any();
    }
    let Some(metafunc) = parameters
        .iter_non_variadic_params()
        .find(|parameter| parameter.parameter.name.as_str() == METAFUNC)
    else {
        return HookEffects::none();
    };
    // a `context` parameter is passed to the calls that ask for one without being named, and a
    // destructuring one reads attributes of what it receives
    if metafunc.parameter.is_context || metafunc.parameter.pattern.is_some() {
        return HookEffects::any();
    }

    let mut visitor = HookBody::default();
    visitor.visit_body(&function.body);
    let reaches_definition =
        visitor.reaches_definition || hook_reaches_test_marks(db, definition, &function.body);
    let arguments = if visitor.any {
        GeneratedArguments::Any
    } else {
        GeneratedArguments::Names(visitor.names.into_boxed_slice())
    };
    let added = if visitor.adds_any {
        AddedFixtureNames::Any
    } else {
        let mut names = visitor.added;
        for function_name in &visitor.added_function_names {
            // a name the hook binds itself reaches something else than the module's function
            let hook_binds_it = place_table(db, definition_body_scope(db, definition))
                .symbol_by_name(function_name)
                .is_some_and(Symbol::is_bound);
            let Some(name) = (!hook_binds_it)
                .then(|| function_name_attribute(db, definition.program_file(db), function_name))
                .flatten()
            else {
                return HookEffects {
                    arguments,
                    added: AddedFixtureNames::Any,
                    reaches_definition,
                };
            };
            if !names.contains(&name) {
                names.push(name);
            }
        }
        AddedFixtureNames::Names(names.into_boxed_slice())
    };
    HookEffects {
        arguments,
        added,
        reaches_definition,
    }
}

/// the attributes of `metafunc` that hold the test's function, its module and its class, which hold
/// the marks pytest applies to the test as their `pytestmark`
const TEST_OBJECTS: [&str; 3] = ["function", "module", "cls"];

/// the builtins that read what they are handed and give back what reaches none of its marks: a
/// `bool`, a type, a number or a string
const READING_BUILTINS: [&str; 9] = [
    "isinstance",
    "issubclass",
    "hasattr",
    "callable",
    "id",
    "type",
    "len",
    "repr",
    "str",
];

/// whether a `pytest_generate_tests` hook may reach the marks pytest applies to a test through the
/// test's function, class or module, which `metafunc` holds, and change the lists of values written
/// in their arguments before pytest applies them
///
/// pytest keeps a mark it applies to a function, class or module in the object's `pytestmark`, and
/// a mark's values are only read where they are written in the mark's arguments (see
/// [`super::failures::written_at`]), and a `pytestmark` list another name holds is not read, so the
/// lists are reached only through a `pytestmark`. a hook reaches them where its body reads a
/// `pytestmark` of anything, or a namespace that holds one: an object's `__dict__` or a function's
/// `__globals__`, `vars(...)`, or `getattr`, `setattr` or `delattr` given a name that is not written
/// out, or that names a `pytestmark` or a namespace. it may reach them too where it hands the test's
/// function, class or module, or a name that comes to hold one, to code it does not read: a call of
/// it or of one of its methods, an argument of a call other than of a builtin that only reads it, an
/// element of a display, or a store into an attribute or an item. comparing one, testing it, or
/// reading an attribute of it other than its `pytestmark`, reaches no mark
fn hook_reaches_test_marks<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    body: &[ast::Stmt],
) -> bool {
    let file = definition.program_file(db);
    let mut reach = MarkReach {
        db,
        file,
        scope: definition_body_scope(db, definition),
        held: Vec::new(),
        reaches: false,
    };
    // a name bound to a test object later in the body may be read earlier, in a loop
    loop {
        let held = reach.held.len();
        reach.visit_body(body);
        if reach.reaches || reach.held.len() == held {
            break;
        }
    }
    reach.reaches
}

struct MarkReach<'db> {
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    /// the hook's body
    scope: ScopeId<'db>,
    /// the names that may come to hold the test's function, class or module
    held: Vec<Name>,
    reaches: bool,
}

impl MarkReach<'_> {
    /// whether `expression` may be the test's function, class or module
    fn is_test_object(&self, expression: &ast::Expr) -> bool {
        match expression {
            ast::Expr::Attribute(attribute) => {
                TEST_OBJECTS.contains(&attribute.attr.as_str()) && is_metafunc(&attribute.value)
            }
            ast::Expr::Name(name) => self.held.contains(&name.id),
            ast::Expr::Named(named) => self.is_test_object(&named.value),
            ast::Expr::If(if_expression) => {
                self.is_test_object(&if_expression.body)
                    || self.is_test_object(&if_expression.orelse)
            }
            ast::Expr::BoolOp(bool_op) => bool_op
                .values
                .iter()
                .any(|value| self.is_test_object(value)),
            _ => false,
        }
    }

    /// whether `callee` is the builtin `builtin`, which neither the hook nor its module rebinds
    fn is_builtin(&self, callee: &ast::Expr, builtin: &str) -> bool {
        let ast::Expr::Name(name) = callee else {
            return false;
        };
        let binds = |scope: ScopeId<'_>| {
            place_table(self.db, scope)
                .symbol_by_name(&name.id)
                .is_some_and(Symbol::is_bound)
        };
        name.id == builtin && !binds(self.scope) && !binds(global_scope(self.db, self.file))
    }

    /// whether a name handed to `getattr`, `setattr` or `delattr` may name a `pytestmark` or a
    /// namespace
    fn may_name_marks(name: Option<&ast::Expr>) -> bool {
        match name {
            Some(ast::Expr::StringLiteral(literal)) => matches!(
                literal.value.to_str(),
                "pytestmark" | "__dict__" | "__globals__"
            ),
            _ => true,
        }
    }

    fn hold(&mut self, target: &ast::Expr) {
        match target {
            ast::Expr::Name(name) => {
                if !self.held.contains(&name.id) {
                    self.held.push(name.id.clone());
                }
            }
            ast::Expr::Starred(starred) => self.hold(&starred.value),
            ast::Expr::Tuple(tuple) => {
                for element in &tuple.elts {
                    self.hold(element);
                }
            }
            ast::Expr::List(list) => {
                for element in &list.elts {
                    self.hold(element);
                }
            }
            // stored where code that is not read may find it
            _ => self.reaches = true,
        }
    }
}

impl<'ast> Visitor<'ast> for MarkReach<'_> {
    fn visit_stmt(&mut self, statement: &'ast ast::Stmt) {
        match statement {
            ast::Stmt::Assign(assign) if self.is_test_object(&assign.value) => {
                for target in &assign.targets {
                    self.hold(target);
                }
            }
            ast::Stmt::AnnAssign(assign)
                if assign
                    .value
                    .as_deref()
                    .is_some_and(|value| self.is_test_object(value)) =>
            {
                self.hold(&assign.target);
            }
            _ => {}
        }
        walk_stmt(self, statement);
    }

    fn visit_expr(&mut self, expression: &'ast ast::Expr) {
        match expression {
            ast::Expr::Attribute(attribute)
                if matches!(
                    attribute.attr.as_str(),
                    "pytestmark" | "__dict__" | "__globals__"
                ) =>
            {
                self.reaches = true;
            }
            // reading or writing an attribute of a test object other than its `pytestmark`, or
            // a namespace, reaches what it holds, not its marks
            ast::Expr::Attribute(attribute) if self.is_test_object(&attribute.value) => {}
            ast::Expr::Call(call) => {
                let callee = call.func.as_ref();
                if self.is_test_object(callee)
                    || matches!(callee, ast::Expr::Attribute(method) if self.is_test_object(&method.value))
                {
                    self.reaches = true;
                }
                if self.is_builtin(callee, "vars") {
                    self.reaches = true;
                }
                let names_attribute = ["getattr", "setattr", "delattr"]
                    .iter()
                    .any(|builtin| self.is_builtin(callee, builtin));
                if names_attribute && Self::may_name_marks(call.arguments.args.get(1)) {
                    self.reaches = true;
                }
                let reads = names_attribute
                    || READING_BUILTINS
                        .iter()
                        .any(|builtin| self.is_builtin(callee, builtin));
                if !reads
                    && (call.arguments.args.iter().any(|argument| {
                        self.is_test_object(match argument {
                            ast::Expr::Starred(starred) => &starred.value,
                            argument => argument,
                        })
                    }) || call
                        .arguments
                        .keywords
                        .iter()
                        .any(|keyword| self.is_test_object(&keyword.value)))
                {
                    self.reaches = true;
                }
                walk_expr(self, expression);
            }
            ast::Expr::List(ast::ExprList { elts, .. })
            | ast::Expr::Tuple(ast::ExprTuple { elts, .. })
            | ast::Expr::Set(ast::ExprSet { elts, .. })
                if elts.iter().any(|element| self.is_test_object(element)) =>
            {
                self.reaches = true;
            }
            ast::Expr::Dict(dict)
                if dict.items.iter().any(|item| {
                    self.is_test_object(&item.value)
                        || item
                            .key
                            .as_ref()
                            .is_some_and(|key| self.is_test_object(key))
                }) =>
            {
                self.reaches = true;
            }
            expression => walk_expr(self, expression),
        }
    }

    fn visit_comprehension(&mut self, comprehension: &'ast ast::Comprehension) {
        if self.is_test_object(&comprehension.iter) {
            self.hold(&comprehension.target);
        }
        walk_comprehension(self, comprehension);
    }
}

/// the body scope of the function `definition` defines
fn definition_body_scope<'db>(db: &'db dyn Db, definition: Definition<'db>) -> ScopeId<'db> {
    let file = definition.program_file(db);
    let module = parsed_module(db, definition.python_file(db)).load(db);
    let DefinitionKind::Function(function) = definition.kind(db) else {
        return definition.scope(db);
    };
    semantic_index(db, file)
        .node_scope(NodeWithScopeRef::Function(function.node(&module)))
        .to_scope_id(db, file)
}

/// the `__name__` of the function the module `file` binds to `name`, as pytest's fixture decorator
/// leaves it: the name of the `def`, when `name` is bound once, to a function decorated by nothing
/// or by the fixture decorator alone, besides what gives back what it is given, and nothing in the
/// module may change its `__name__`
///
/// pytest's fixture decorator gives back the function itself before pytest 8.4, and since then an
/// object `functools.update_wrapper` gives the function's `__name__`
pub(super) fn function_name_attribute<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    name: &Name,
) -> Option<Name> {
    let resolution = definitions_for_module_global(db, file, name)?;
    let [definition] = resolution.definitions() else {
        return None;
    };
    let DefinitionKind::Function(function) = definition.kind(db) else {
        return None;
    };
    let module = parsed_module(db, file.python_file(db)).load(db);
    let node = function.node(&module);
    let changing = node
        .decorator_list
        .iter()
        .filter(|decorator| !super::fixtures::gives_back_its_argument(db, *definition, decorator))
        .count();
    match changing {
        0 => {}
        1 if super::fixtures::fixture_declaration(db, *definition).is_some() => {}
        _ => return None,
    }
    let mut uses = FunctionUses {
        db,
        file,
        name,
        changes_name: false,
    };
    uses.visit_body(module.suite());
    (!uses.changes_name).then(|| node.name.id.clone())
}

/// whether code may change the `__name__` of the function a module binds to `name`: anything but
/// reading that attribute or calling the function, where `name` is not bound to something else
struct FunctionUses<'db, 'a> {
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    name: &'a Name,
    changes_name: bool,
}

impl<'ast> Visitor<'ast> for FunctionUses<'_, '_> {
    fn visit_stmt(&mut self, statement: &'ast ast::Stmt) {
        if let ast::Stmt::FunctionDef(function) = statement {
            for decorator in &function.decorator_list {
                self.visit_decorator(decorator);
            }
            self.visit_parameters(&function.parameters);
            // a function that binds the name itself reaches something else by it
            let body = semantic_index(self.db, self.file)
                .node_scope(NodeWithScopeRef::Function(function))
                .to_scope_id(self.db, self.file);
            let table = place_table(self.db, body);
            let binds_it = table
                .symbol_by_name(self.name)
                .is_some_and(|symbol| symbol.is_bound() && !symbol.is_global());
            if !binds_it {
                self.visit_body(&function.body);
            }
            return;
        }
        walk_stmt(self, statement);
    }

    fn visit_expr(&mut self, expression: &'ast ast::Expr) {
        match expression {
            ast::Expr::Attribute(attribute)
                if attribute.attr.as_str() == "__name__"
                    && attribute.ctx.is_load()
                    && attribute
                        .value
                        .as_name_expr()
                        .is_some_and(|value| value.id == *self.name) => {}
            ast::Expr::Call(call)
                if call
                    .func
                    .as_name_expr()
                    .is_some_and(|callee| callee.id == *self.name) =>
            {
                self.visit_arguments(&call.arguments);
            }
            ast::Expr::Name(name) if name.id == *self.name => self.changes_name = true,
            expression => walk_expr(self, expression),
        }
    }
}

/// collects the names a hook's body parametrizes directly and the names it adds to
/// `metafunc.fixturenames`, and whether `metafunc` may reach anything else
#[derive(Default)]
struct HookBody {
    names: Vec<Name>,
    any: bool,
    /// the names spelled in what it adds to `metafunc.fixturenames`
    added: Vec<Name>,
    /// the functions whose `__name__` it adds to `metafunc.fixturenames`
    added_function_names: Vec<Name>,
    /// whether it may add any name to `metafunc.fixturenames`
    adds_any: bool,
    /// whether it may change the marks of `metafunc.definition`, the test's item
    reaches_definition: bool,
}

impl HookBody {
    /// `Metafunc.parametrize(argnames, argvalues, indirect=False, ...)`
    fn parametrize(&mut self, arguments: &ast::Arguments) {
        if arguments.args.iter().any(ast::Expr::is_starred_expr)
            || arguments
                .keywords
                .iter()
                .any(|keyword| keyword.arg.is_none())
        {
            self.any = true;
            return;
        }
        // `True` makes every name indirect. a list makes the names it holds indirect, which is
        // not followed: every name is then taken as direct
        if arguments.find_keyword("indirect").is_some_and(|indirect| {
            matches!(
                indirect.value,
                ast::Expr::BooleanLiteral(ast::ExprBooleanLiteral { value: true, .. })
            )
        }) {
            return;
        }
        let argnames = arguments.args.first().or_else(|| {
            arguments
                .find_keyword("argnames")
                .map(|keyword| &keyword.value)
        });
        match argnames.and_then(parametrize_names) {
            Some(names) => {
                for name in names {
                    if !self.names.contains(&name) {
                        self.names.push(name);
                    }
                }
            }
            None => self.any = true,
        }
    }
}

fn is_metafunc(expression: &ast::Expr) -> bool {
    expression
        .as_name_expr()
        .is_some_and(|name| name.id == METAFUNC)
}

/// whether `expression` is `metafunc.definition`, the test's item
fn is_definition(expression: &ast::Expr) -> bool {
    expression.as_attribute_expr().is_some_and(|attribute| {
        attribute.attr.as_str() == "definition" && is_metafunc(&attribute.value)
    })
}

/// the methods of a node that read its marks by name (`Node.get_closest_marker`,
/// `Node.iter_markers`, `Node.iter_markers_with_node`)
const MARK_READERS: [&str; 3] = [
    "get_closest_marker",
    "iter_markers",
    "iter_markers_with_node",
];

/// the attributes of a node that hold a string
const NAME_ATTRIBUTES: [&str; 3] = ["nodeid", "name", "originalname"];

/// whether `arguments`, of one of [`MARK_READERS`], name a mark other than `parametrize`, a string
/// written out
fn reads_other_mark(arguments: &ast::Arguments) -> bool {
    let name = match (&*arguments.args, &*arguments.keywords) {
        ([name], []) => name,
        ([], [keyword]) if keyword.arg.as_ref().is_some_and(|arg| arg == "name") => &keyword.value,
        _ => return false,
    };
    name.as_string_literal_expr()
        .is_some_and(|name| name.value.to_str() != "parametrize")
}

/// whether `expression` is `metafunc.fixturenames`
fn is_fixturenames(expression: &ast::Expr) -> bool {
    expression.as_attribute_expr().is_some_and(|attribute| {
        attribute.attr.as_str() == "fixturenames" && is_metafunc(&attribute.value)
    })
}

impl HookBody {
    /// a call of a method of `metafunc.fixturenames`
    fn fixturenames_method(&mut self, method: &str, arguments: &ast::Arguments) {
        if arguments.args.iter().any(ast::Expr::is_starred_expr) || !arguments.keywords.is_empty() {
            self.adds_any = true;
            return;
        }
        match (method, &*arguments.args) {
            ("append", [added]) | ("insert", [_, added]) => self.add(added),
            (
                "extend",
                [
                    ast::Expr::List(ast::ExprList { elts, .. })
                    | ast::Expr::Tuple(ast::ExprTuple { elts, .. }),
                ],
            ) => {
                for added in elts {
                    self.add(added);
                }
            }
            // these read the list or take names out of it
            ("index" | "count" | "remove" | "pop" | "clear" | "sort" | "reverse" | "copy", _) => {}
            _ => self.adds_any = true,
        }
    }

    /// one name added to `metafunc.fixturenames`
    fn add(&mut self, added: &ast::Expr) {
        match added {
            ast::Expr::StringLiteral(literal) => {
                let name = Name::new(literal.value.to_str());
                if !self.added.contains(&name) {
                    self.added.push(name);
                }
            }
            ast::Expr::Attribute(attribute)
                if attribute.attr.as_str() == "__name__"
                    && let ast::Expr::Name(function) = attribute.value.as_ref() =>
            {
                if !self.added_function_names.contains(&function.id) {
                    self.added_function_names.push(function.id.clone());
                }
            }
            _ => self.adds_any = true,
        }
    }
}

impl<'ast> Visitor<'ast> for HookBody {
    fn visit_stmt(&mut self, statement: &'ast ast::Stmt) {
        match statement {
            // iterating the list reads its names
            ast::Stmt::For(for_statement) if is_fixturenames(&for_statement.iter) => {
                self.visit_expr(&for_statement.target);
                self.visit_body(&for_statement.body);
                self.visit_body(&for_statement.orelse);
            }
            statement => walk_stmt(self, statement),
        }
    }

    fn visit_comprehension(&mut self, comprehension: &'ast ast::Comprehension) {
        if is_fixturenames(&comprehension.iter) {
            self.visit_expr(&comprehension.target);
            for condition in &comprehension.ifs {
                self.visit_expr(condition);
            }
        } else {
            walk_comprehension(self, comprehension);
        }
    }

    fn visit_expr(&mut self, expression: &'ast ast::Expr) {
        match expression {
            ast::Expr::Call(call)
                if let ast::Expr::Attribute(method) = call.func.as_ref()
                    && is_fixturenames(&method.value) =>
            {
                self.fixturenames_method(method.attr.as_str(), &call.arguments);
                self.visit_arguments(&call.arguments);
            }
            // testing whether a name is in the list reads it
            ast::Expr::Compare(compare)
                if compare
                    .ops
                    .iter()
                    .all(|op| matches!(op, ast::CmpOp::In | ast::CmpOp::NotIn)) =>
            {
                for (index, operand) in compare.operands.iter().enumerate() {
                    if index == 0 || !is_fixturenames(operand) {
                        self.visit_expr(operand);
                    }
                }
            }
            ast::Expr::Attribute(attribute)
                if attribute.attr.as_str() == "fixturenames" && is_metafunc(&attribute.value) =>
            {
                self.adds_any = true;
            }
            ast::Expr::Call(call)
                if let ast::Expr::Attribute(method) = call.func.as_ref()
                    && method.attr.as_str() == "parametrize"
                    && is_metafunc(&method.value) =>
            {
                self.parametrize(&call.arguments);
                self.visit_arguments(&call.arguments);
            }
            // reading a mark other than `parametrize` off the test's item, or its name, changes no
            // mark: what is read is a mark of another name, or a string
            ast::Expr::Call(call)
                if let ast::Expr::Attribute(method) = call.func.as_ref()
                    && MARK_READERS.contains(&method.attr.as_str())
                    && is_definition(&method.value)
                    && reads_other_mark(&call.arguments) =>
            {
                self.visit_arguments(&call.arguments);
            }
            ast::Expr::Attribute(attribute)
                if NAME_ATTRIBUTES.contains(&attribute.attr.as_str())
                    && attribute.ctx.is_load()
                    && is_definition(&attribute.value) => {}
            // any other use of the test's item may change its marks
            ast::Expr::Attribute(attribute)
                if attribute.attr.as_str() == "definition"
                    && attribute.ctx.is_load()
                    && is_metafunc(&attribute.value) =>
            {
                self.reaches_definition = true;
            }
            ast::Expr::Attribute(attribute)
                if SUPPLYING_NOTHING.contains(&attribute.attr.as_str())
                    && attribute.ctx.is_load()
                    && is_metafunc(&attribute.value) => {}
            // what else `metafunc` holds may parametrize. what the test's function, class and
            // module reach of its marks is read on its own (see `hook_reaches_test_marks`)
            ast::Expr::Attribute(attribute) if is_metafunc(&attribute.value) => {
                self.any = true;
                self.reaches_definition |= attribute.attr.as_str() == "definition";
            }
            ast::Expr::Name(name)
                if matches!(
                    name.id.as_str(),
                    METAFUNC | "locals" | "vars" | "eval" | "exec"
                ) =>
            {
                self.any = true;
                self.reaches_definition = true;
            }
            expression => walk_expr(self, expression),
        }
    }
}
