//! the parameters pytest fills from fixtures
//!
//! pytest asks the fixtures for the names `getfuncargnames` (`_pytest/compat.py`) reads off
//! `inspect.signature` of the function it holds: the parameters that can be passed by keyword and
//! have no default, less the receiver of a method and the first few a `mock.patch` decorator fills
//! with the mocks it makes. a decorator stands between the `def` and the function pytest holds, so
//! the parameters are read off the `def` only where every decorator is known to leave pytest a
//! signature with the same parameters: a mark or a patch, which wrap the function in one whose
//! signature `inspect.signature` follows back to it, or a decorator whose type says it gives back
//! the very function it is applied to

use ruff_db::parsed::parsed_module;
use ruff_python_ast::name::Name;
use ruff_python_ast::{self as ast};
use ruff_text_size::TextRange;
use ty_python_core::definition::{Definition, DefinitionKind};
use ty_python_core::scope::ScopeKind;
use ty_python_core::semantic_index;

use ty_module_resolver::KnownModule;

use super::RoleReading;
use super::fixtures::{gives_back_its_argument, is_known_class_instance};
use super::is_pytest_fixture;
use crate::Db;
use crate::place::known_module_symbol;
use crate::types::call::CallArguments;
use crate::types::dedicated::role::FunctionFrameworkRole;
use crate::types::infer::{FunctionDecoratorInference, function_known_decorators};
use crate::types::{
    FunctionType, KnownClass, ProgramEnvironment, Type, definition_expression_type,
};

/// the names pytest certainly asks the fixtures for when it calls `function`, a test or a
/// fixture, in the order of its parameters, as the check pass and the editor read its role (see
/// [`collected_role`](super::collected_role))
///
/// a parameter left out is either not filled from a fixture, or not known to be. none is known
/// where a decorator may change the signature pytest reads (see [`fixture_argument_names`])
pub(in crate::types) fn requested_fixture_names<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
) -> &'db [Name] {
    fixture_argument_names(db, function).unwrap_or_default()
}

/// the names pytest asks the fixtures for when it calls `function`, a test or a fixture, in the
/// order of its parameters, or `None` when they are not known: where a decorator may change the
/// signature pytest reads, or `function` is not one pytest calls. the role is read as the check
/// pass and the editor read it, which may read the project (see
/// [`collected_role`](super::collected_role))
pub(super) fn fixture_argument_names<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
) -> Option<&'db [Name]> {
    super::project::assert_outside_home("pytest::arguments::fixture_argument_names");
    fixture_argument_names_query(db, function)
}

/// see [`fixture_argument_names`]
#[salsa::tracked(
    returns(as_deref),
    cycle_initial = |_, _, _, _| None,
    heap_size = ruff_memory_usage::heap_size,
)]
fn fixture_argument_names_query<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
) -> Option<Box<[Name]>> {
    argument_names(db, function, RoleReading::Collected)
}

/// see [`fixture_argument_names`], with the role at home (see
/// [`function_framework_role`](crate::types::dedicated::role::function_framework_role))
#[salsa::tracked(
    returns(as_deref),
    cycle_initial = |_, _, _, _| None,
    heap_size = ruff_memory_usage::heap_size,
)]
pub(super) fn home_fixture_argument_names<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
) -> Option<Box<[Name]>> {
    let _home =
        super::project::HomeComputation::enter("pytest::arguments::home_fixture_argument_names");
    argument_names(db, function, RoleReading::Home)
}

/// see [`fixture_argument_names`], with the role read by `reading`
fn argument_names<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
    reading: RoleReading,
) -> Option<Box<[Name]>> {
    let signature = signature_reading(db, function, reading)?;
    let module = parsed_module(db, function.python_file(db)).load(db);
    let node = function.node(db, function.file(db), &module);
    Some(
        parameters_pytest_reads(&node.parameters, signature.receiver, signature.patched)?
            .into_iter()
            .map(|parameter| parameter.parameter.name.id.clone())
            .collect(),
    )
}

/// a parameter of a `def` that is being written, as completion asks whether pytest fills it
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParameterSlot {
    /// the parameter whose name is at this range
    Named(TextRange),
    /// one not written yet, at `index` among the parameters that can be passed by position or
    /// keyword, or among the keyword-only ones
    New { keyword_only: bool, index: usize },
}

/// whether pytest asks the fixtures for the parameter `slot` of `function`, a test or a fixture
pub(in crate::types) fn fills_parameter<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
    slot: ParameterSlot,
) -> bool {
    let Some(reading) = signature_reading(db, function, RoleReading::Collected) else {
        return false;
    };
    let module = parsed_module(db, function.python_file(db)).load(db);
    let parameters = &function.node(db, function.file(db), &module).parameters;
    match slot {
        ParameterSlot::Named(range) => {
            parameters_pytest_reads(parameters, reading.receiver, reading.patched).is_some_and(
                |read| {
                    read.iter()
                        .any(|parameter| parameter.parameter.name.range == range)
                },
            )
        }
        ParameterSlot::New {
            keyword_only,
            index,
        } => read_parameters(
            parameters,
            Some((keyword_only, index)),
            reading.receiver,
            reading.patched,
        )
        .is_some_and(|read| read.contains(&None)),
    }
}

/// whether `mock.patch` decorators of `function`, a test, or of the class it is defined in, fill
/// some of its parameters, or `None` when its signature is not read: the function pytest finds is
/// then a patch's wrapper, whose list of patches a patch of a subclass appends to (see
/// [`super::verification`])
pub(super) fn is_patched<'db>(db: &'db dyn Db, function: FunctionType<'db>) -> Option<bool> {
    Some(signature_reading(db, function, RoleReading::Collected)?.patched > 0)
}

/// what pytest drops from the parameters of a function it calls before it asks the fixtures for
/// the rest
struct SignatureReading {
    receiver: Receiver,
    /// how many parameters `mock.patch` decorators fill
    patched: usize,
}

/// how pytest reads the signature of `function`, a test or a fixture, or `None` when a decorator
/// may change the signature it reads, or `function` is not one pytest calls, with its role read by
/// `reading`
fn signature_reading<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
    reading: RoleReading,
) -> Option<SignatureReading> {
    let role = reading.role(db, function)?;
    let definition = function.definition(db);
    let module = parsed_module(db, function.python_file(db)).load(db);
    let node = function.node(db, function.file(db), &module);
    let decorators = Decorators {
        db,
        env: &ProgramEnvironment::from_file(function.program_file(db)),
        definition,
        function: Some(function),
        types: function_known_decorators(db, definition),
    };

    let index = semantic_index(db, definition.program_file(db));
    let enclosing_class = match index.scope(definition.file_scope(db)).kind() {
        ScopeKind::Module => None,
        ScopeKind::Class => index
            .scope(definition.file_scope(db))
            .node()
            .as_class()
            .map(|class| index.expect_single_definition(db, class)),
        _ => return None,
    };

    let (wrapping, receiver) = match role {
        FunctionFrameworkRole::PytestTest => {
            let mut wrapping = decorators.wrapping(&node.decorator_list)?;
            // a `mock.patch` of the class patches each of its attributes whose name starts with
            // `patch.TEST_PREFIX`, `"test"`, and passes the method the mocks it makes too
            if let Some(class) = enclosing_class
                && node.name.starts_with("test")
            {
                let patched = class_patches(db, class)?;
                if patched > 0 && wrapping.descriptor.is_some() {
                    // the patch sets a function in place of the `staticmethod` or `classmethod`
                    return None;
                }
                wrapping.patched += patched;
            }
            // pytest takes the function out of a `staticmethod` or `classmethod` it finds in the
            // class's `__dict__`, and hands `getfuncargnames` the class of a method unless what it
            // found there was a `staticmethod`
            let receiver =
                if enclosing_class.is_some() && wrapping.descriptor != Some(Descriptor::Static) {
                    Receiver::FirstName
                } else {
                    Receiver::None
                };
            (wrapping, receiver)
        }
        FunctionFrameworkRole::PytestFixture => {
            let position = node.decorator_list.iter().position(|decorator| {
                let callee = match &decorator.expression {
                    ast::Expr::Call(call) => call.func.as_ref(),
                    expression => expression,
                };
                decorators
                    .types
                    .expression_type(callee)
                    .is_some_and(|callee| is_pytest_fixture(db, callee))
            })?;
            let (above, below) = node.decorator_list.split_at(position);
            let wrapping = decorators.wrapping(&below[1..])?;
            // pytest reads the fixture off its module, or off an instance of its class, and calls
            // the function the fixture decorator was applied to, bound to that instance. a
            // `staticmethod` above the fixture decorator gives back the fixture unbound
            let unbound_above = decorators.above_fixture(above)?;
            let receiver = match (enclosing_class, wrapping.descriptor) {
                // a module's attribute is never bound, and pytest does not take a `staticmethod`
                // in a module for the fixture it holds
                (None, None) if !unbound_above => Receiver::None,
                (None, _) => return None,
                (Some(_), _) if unbound_above => {
                    if wrapping.descriptor.is_some() {
                        return None;
                    }
                    Receiver::None
                }
                (Some(_), Some(Descriptor::Static)) => Receiver::None,
                // a class that pytest does not collect has its fixtures read only if it is
                // registered as a plugin, which may be the class itself rather than an instance of
                // it: the first parameter is then asked for too, so leaving it out only leaves it
                // unreported
                (Some(_), Some(Descriptor::Class) | None) => Receiver::Bound,
            };
            (wrapping, receiver)
        }
        FunctionFrameworkRole::Composable => return None,
    };

    Some(SignatureReading {
        receiver,
        patched: wrapping.patched,
    })
}

/// how many mocks the `mock.patch` decorators of the class `class` pass a method they patch, or
/// `None` when one of them passes a number that cannot be read. a decorator that is no patch is
/// read where the names a test's marks pass are (see [`super::marks_may_supply`])
fn class_patches<'db>(db: &'db dyn Db, class: Definition<'db>) -> Option<usize> {
    let DefinitionKind::Class(class_ref) = class.kind(db) else {
        return Some(0);
    };
    let module = parsed_module(db, class.python_file(db)).load(db);
    let env = ProgramEnvironment::from_file(class.program_file(db));
    let mut patched = 0;
    for decorator in &class_ref.node(&module).decorator_list {
        match class_mock_patch(db, &env, class, decorator) {
            MockPatch::Passes(supplied) => patched += supplied,
            MockPatch::Unread => return None,
            MockPatch::NotAPatch => {}
        }
    }
    Some(patched)
}

/// what `decorator` of the class `class` passes the methods it patches, as a `unittest.mock`
/// patch (see [`mock_patch`])
pub(super) fn class_mock_patch<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: Definition<'db>,
    decorator: &ast::Decorator,
) -> MockPatch {
    mock_patch(db, env, class, decorator, &|expression| {
        Some(definition_expression_type(db, class, expression))
    })
}

/// the names pytest asks the fixtures for when it calls `function`, a function of a module that an
/// assignment applies the fixture decorator to, as pytest-mock declares `mocker`:
///
/// ```py
/// def _mocker(pytestconfig): ...
///
/// mocker = pytest.fixture()(_mocker)
/// ```
///
/// `None` when `function` is decorated or not a module's, which leaves what pytest reads unknown
pub(super) fn applied_fixture_argument_names<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
) -> Option<Box<[Name]>> {
    let definition = function.definition(db);
    if !definition.file_scope(db).is_global() {
        return None;
    }
    let module = parsed_module(db, function.python_file(db)).load(db);
    let node = function.node(db, function.file(db), &module);
    if !node.decorator_list.is_empty() {
        return None;
    }
    Some(
        parameters_pytest_reads(&node.parameters, Receiver::None, 0)?
            .into_iter()
            .map(|parameter| parameter.parameter.name.id.clone())
            .collect(),
    )
}

/// whether a decorator of `function`, a test, may give it marks beyond the ones it is written
/// with: any decorator but a mark, a `staticmethod`, a `classmethod` or a `unittest.mock` patch,
/// none of which gives the function a mark
pub(super) fn decorators_may_mark<'db>(db: &'db dyn Db, definition: Definition<'db>) -> bool {
    let DefinitionKind::Function(function) = definition.kind(db) else {
        return true;
    };
    let module = parsed_module(db, definition.python_file(db)).load(db);
    let node = function.node(&module);
    let decorators = Decorators {
        db,
        env: &ProgramEnvironment::from_file(definition.program_file(db)),
        definition,
        function: None,
        types: function_known_decorators(db, definition),
    };
    node.decorator_list.iter().any(|decorator| {
        let is_descriptor = matches!(
            decorators.decorator_type(decorator),
            Some(Type::ClassLiteral(class))
                if class.is_known(db, KnownClass::Staticmethod)
                    || class.is_known(db, KnownClass::Classmethod)
        );
        !decorators.is_mark(decorator)
            && !is_descriptor
            && matches!(decorators.mock_patch(decorator), MockPatch::NotAPatch)
    })
}

/// the parameters whose names `getfuncargnames` reads off `parameters`: those that can be passed
/// by keyword and have no default, less the receiver and the first `patched`, which `mock.patch`
/// decorators fill
fn parameters_pytest_reads(
    parameters: &ast::Parameters,
    receiver: Receiver,
    patched: usize,
) -> Option<Vec<&ast::ParameterWithDefault>> {
    Some(
        read_parameters(parameters, None, receiver, patched)?
            .into_iter()
            .flatten()
            .collect(),
    )
}

/// the parameters [`parameters_pytest_reads`] reads off `parameters` with one more being written
/// among them, with no default, at `new`: an index among the parameters that can be passed by
/// position or keyword, or among the keyword-only ones. the new one is read as `None`
fn read_parameters<'a>(
    parameters: &'a ast::Parameters,
    new: Option<(bool, usize)>,
    receiver: Receiver,
    patched: usize,
) -> Option<Vec<Option<&'a ast::ParameterWithDefault>>> {
    // a `.by` module's destructuring or `context` parameter is lowered to a parameter of the
    // transpiler's choosing
    if parameters
        .iter()
        .map(ast::AnyParameterRef::as_parameter)
        .any(|parameter| parameter.pattern.is_some() || parameter.is_context)
    {
        return None;
    }

    let listed = |list: &'a [ast::ParameterWithDefault], keyword_only: bool| {
        let mut listed: Vec<Option<&'a ast::ParameterWithDefault>> =
            list.iter().map(Some).collect();
        if let Some((new_keyword_only, index)) = new
            && new_keyword_only == keyword_only
        {
            if index > listed.len() {
                return None;
            }
            listed.insert(index, None);
        }
        Some(listed)
    };
    let args = listed(&parameters.args, false)?;
    let kwonlyargs = listed(&parameters.kwonlyargs, true)?;
    let has_no_default = |parameter: Option<&ast::ParameterWithDefault>| {
        parameter.is_none_or(|parameter| parameter.default.is_none())
    };

    let mut names: Vec<Option<&'a ast::ParameterWithDefault>> = args
        .iter()
        .chain(&kwonlyargs)
        .copied()
        .filter(|parameter| has_no_default(*parameter))
        .collect();
    match receiver {
        Receiver::None => {}
        Receiver::FirstName => {
            if parameters.posonlyargs.is_empty() && !names.is_empty() {
                names.remove(0);
            }
        }
        Receiver::Bound => {
            if parameters.posonlyargs.is_empty() {
                if let Some(first) = args.first() {
                    // the first of `args`, when it has no default, is the first name
                    if has_no_default(*first) {
                        names.remove(0);
                    }
                } else if parameters.vararg.is_none() {
                    // `inspect.signature` refuses a method with no positional parameter, and pytest
                    // fails to collect it
                    return None;
                }
            }
        }
    }
    let supplied = patched.min(names.len());
    names.drain(..supplied);
    Some(names)
}

/// what `getfuncargnames` takes for the receiver of a method
#[derive(Clone, Copy)]
enum Receiver {
    None,
    /// it is given the class of a test method, and drops the first name it collects, unless the
    /// function has a positional-only parameter
    FirstName,
    /// `inspect.signature` of a bound method drops its first parameter when it is positional
    Bound,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Descriptor {
    Static,
    Class,
}

/// what the decorators between the `def` and the function pytest holds do to its signature
struct Wrapping {
    /// the `staticmethod` or `classmethod` holding the function, which only marks may wrap
    descriptor: Option<Descriptor>,
    /// how many arguments `mock.patch` decorators pass ahead of the ones pytest passes
    patched: usize,
}

/// what a decorator passes the function it wraps, as a `unittest.mock` patch
pub(super) enum MockPatch {
    NotAPatch,
    /// this many mocks, ahead of pytest's arguments
    Passes(usize),
    /// a patch, passing a number of mocks that cannot be read
    Unread,
}

struct Decorators<'a, 'db> {
    db: &'db dyn Db,
    env: &'a ProgramEnvironment<'db>,
    /// the `def` the decorators are applied to
    definition: Definition<'db>,
    /// the function it defines, when it is known
    function: Option<FunctionType<'db>>,
    types: &'db FunctionDecoratorInference<'db>,
}

impl<'db> Decorators<'_, 'db> {
    /// what `decorators`, outermost first, do to the signature pytest reads, or `None` when one of
    /// them may change its parameters
    fn wrapping(&self, decorators: &[ast::Decorator]) -> Option<Wrapping> {
        let mut wrapping = Wrapping {
            descriptor: None,
            patched: 0,
        };
        // whether the decorators so far give back the `def` itself
        let mut is_def = true;
        for decorator in decorators.iter().rev() {
            // a mark stores itself on the function and gives it back
            if self.is_mark(decorator)
                || gives_back_its_argument(self.db, self.definition, decorator)
            {
                continue;
            }
            if wrapping.descriptor.is_some() {
                return None;
            }
            match self.decorator_type(decorator) {
                Some(Type::ClassLiteral(class))
                    if class.is_known(self.db, KnownClass::Staticmethod) =>
                {
                    wrapping.descriptor = Some(Descriptor::Static);
                }
                Some(Type::ClassLiteral(class))
                    if class.is_known(self.db, KnownClass::Classmethod) =>
                {
                    wrapping.descriptor = Some(Descriptor::Class);
                }
                _ => match self.mock_patch(decorator) {
                    MockPatch::Passes(supplied) => wrapping.patched += supplied,
                    MockPatch::Unread => return None,
                    MockPatch::NotAPatch if is_def && self.gives_back_the_def(decorator) => {
                        continue;
                    }
                    MockPatch::NotAPatch => return None,
                },
            }
            is_def = false;
        }
        Some(wrapping)
    }

    /// whether the decorators above the fixture decorator, outermost first, leave pytest the
    /// fixture: `Some(true)` when they leave it unbound, `None` when they may not leave it at all
    fn above_fixture(&self, decorators: &[ast::Decorator]) -> Option<bool> {
        let mut unbound = false;
        for decorator in decorators.iter().rev() {
            if self.is_mark(decorator)
                || gives_back_its_argument(self.db, self.definition, decorator)
            {
                continue;
            }
            match self.decorator_type(decorator) {
                Some(Type::ClassLiteral(class))
                    if !unbound && class.is_known(self.db, KnownClass::Staticmethod) =>
                {
                    unbound = true;
                }
                _ => return None,
            }
        }
        Some(unbound)
    }

    fn mock_patch(&self, decorator: &ast::Decorator) -> MockPatch {
        mock_patch(
            self.db,
            self.env,
            self.definition,
            decorator,
            &|expression| self.types.expression_type(expression),
        )
    }

    /// whether `decorator`, applied to the `def`, gives back that very function: its type says the
    /// call returns the type of the function, which nothing but the function inhabits
    fn gives_back_the_def(&self, decorator: &ast::Decorator) -> bool {
        let (Some(decorator), Some(function)) = (self.decorator_type(decorator), self.function)
        else {
            return false;
        };
        let argument = Type::FunctionLiteral(function);
        decorator
            .try_call(self.db, self.env, &CallArguments::positional([argument]))
            .is_ok_and(|bindings| {
                matches!(
                    bindings.return_type(self.db, self.env),
                    Type::FunctionLiteral(returned)
                        if returned.definition(self.db) == self.definition
                )
            })
    }

    fn decorator_type(&self, decorator: &ast::Decorator) -> Option<Type<'db>> {
        self.types.expression_type(&decorator.expression)
    }

    /// whether `decorator` is a pytest mark, `pytest.mark.<name>` called or not, or one a variable
    /// holds
    fn is_mark(&self, decorator: &ast::Decorator) -> bool {
        super::is_mark(self.db, self.env, self.definition, decorator)
    }
}

/// how many mocks `decorator`, a `unittest.mock` patch, passes the function it wraps ahead of
/// pytest's arguments
///
/// a patch passes one when its `new` is the `mock.DEFAULT` sentinel, as it is when left out,
/// and pytest counts those it passes so (`num_mock_patch_args`). `patch.multiple` passes what
/// it makes by keyword and `patch.dict` passes nothing; both wrap the function all the same
fn mock_patch<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    definition: Definition<'db>,
    decorator: &ast::Decorator,
    type_of: &dyn Fn(&ast::Expr) -> Option<Type<'db>>,
) -> MockPatch {
    let ast::Expr::Call(call) = &decorator.expression else {
        return MockPatch::NotAPatch;
    };
    let is_patcher = |expression: &ast::Expr| {
        is_known_class_instance(
            db,
            definition,
            type_of(expression),
            "_patcher",
            &[KnownModule::UnittestMock],
        )
    };
    let new_position = if is_patcher(&call.func) {
        1
    } else if let ast::Expr::Attribute(method) = call.func.as_ref()
        && is_patcher(&method.value)
    {
        match method.attr.as_str() {
            "object" => 2,
            "multiple" | "dict" => return MockPatch::Passes(0),
            _ => return MockPatch::NotAPatch,
        }
    } else {
        return MockPatch::NotAPatch;
    };

    if call.arguments.args.iter().any(ast::Expr::is_starred_expr)
        || call
            .arguments
            .keywords
            .iter()
            .any(|keyword| keyword.arg.is_none())
    {
        return MockPatch::Unread;
    }
    let Some(new) = call.arguments.find_argument_value("new", new_position) else {
        return MockPatch::Passes(1);
    };
    // the stubs leave `DEFAULT` dynamic, so only a `new` that cannot be the sentinel is known
    // not to be it
    let sentinel = known_module_symbol(db, env, KnownModule::UnittestMock, "_SentinelObject")
        .place
        .ignore_possibly_undefined()
        .and_then(|sentinel| sentinel.to_instance_approximation(db, env));
    let is_not_sentinel = sentinel
        .zip(type_of(new))
        .is_some_and(|(sentinel, new)| new.is_disjoint_from(db, env, sentinel));
    if is_not_sentinel {
        MockPatch::Passes(0)
    } else {
        MockPatch::Unread
    }
}

#[cfg(test)]
mod tests {
    use ruff_db::files::system_path_to_file;
    use ruff_db::parsed::parsed_module;
    use ty_python_core::semantic_index;

    use super::requested_fixture_names;
    use crate::db::tests::TestDbBuilder;
    use crate::types::infer_definition_types;

    /// the names pytest asks the fixtures for when it calls `target` in `/src/test_it.py`, a
    /// function or a method written `Class.method`
    fn requested(source: &str, target: &str) -> Vec<String> {
        let db = TestDbBuilder::new()
            .with_site_packages("/sp")
            .with_file(
                "/sp/pytest/__init__.pyi",
                "from _pytest.fixtures import fixture as fixture\n",
            )
            .with_file("/sp/_pytest/__init__.pyi", "")
            .with_file(
                "/sp/_pytest/fixtures.pyi",
                "class FixtureFunctionDefinition: ...\n\
                 def fixture(function=..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...\n",
            )
            .with_file("/src/test_it.py", &ruff_python_trivia::textwrap::dedent(source))
            .build()
            .expect("valid test database");

        let file = system_path_to_file(&db, "/src/test_it.py").expect("test module exists");
        let program_file = crate::Db::program_file(&db, file);
        let module = parsed_module(&db, program_file.python_file(&db)).load(&db);
        let mut body = module.suite();
        let mut path = target.split('.').peekable();
        let function = loop {
            let name = path.next().expect("target names a function");
            if path.peek().is_none() {
                break body
                    .iter()
                    .find_map(|statement| {
                        statement
                            .as_function_def_stmt()
                            .filter(|function| function.name.as_str() == name)
                    })
                    .expect("target function exists");
            }
            body = &body
                .iter()
                .find_map(|statement| {
                    statement
                        .as_class_def_stmt()
                        .filter(|class| class.name.as_str() == name)
                })
                .expect("target class exists")
                .body;
        };
        let index = semantic_index(&db, program_file);
        let definition = index.expect_single_definition(&db, function);
        let function = infer_definition_types(&db, definition)
            .function_type(definition)
            .expect("a function type");
        requested_fixture_names(&db, function)
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    #[test]
    fn takes_the_parameters_passed_by_keyword_without_a_default() {
        let source = r#"
            def test_it(a, /, b, c=1, *args, d, e=1, **kwargs): ...
        "#;
        assert_eq!(requested(source, "test_it"), ["b", "d"]);

        let source = r#"
            def test_it(__a, b, c=1, *args, d, e=1, **kwargs): ...
        "#;
        assert_eq!(requested(source, "test_it"), ["__a", "b", "d"]);
    }

    #[test]
    fn a_module_level_function_has_no_receiver() {
        let source = r#"
            import pytest

            @pytest.fixture
            def fixture(self, a): ...

            def test_it(self, a): ...
        "#;
        assert_eq!(requested(source, "fixture"), ["self", "a"]);
        assert_eq!(requested(source, "test_it"), ["self", "a"]);
    }

    #[test]
    fn a_fixture_method_is_bound_to_its_receiver() {
        let source = r#"
            import pytest

            class TestIt:
                @pytest.fixture
                def method(self, a): ...

                @pytest.fixture
                @classmethod
                def on_class(cls, a): ...

                @pytest.fixture
                @staticmethod
                def unbound(a, b): ...

                @staticmethod
                @pytest.fixture
                def unbound_fixture(self, a): ...

                @pytest.fixture
                def variadic(*args, a): ...

                @pytest.fixture
                def receiver_only_by_keyword(*, a): ...
        "#;
        assert_eq!(requested(source, "TestIt.method"), ["a"]);
        assert_eq!(requested(source, "TestIt.on_class"), ["a"]);
        assert_eq!(requested(source, "TestIt.unbound"), ["a", "b"]);
        assert_eq!(requested(source, "TestIt.unbound_fixture"), ["self", "a"]);
        assert_eq!(requested(source, "TestIt.variadic"), ["a"]);
        // `inspect.signature` refuses it, and pytest fails to collect the class
        assert_eq!(
            requested(source, "TestIt.receiver_only_by_keyword"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn leaves_out_the_mocks_a_patch_passes() {
        let source = r#"
            import os
            from unittest import mock
            from unittest.mock import patch

            @patch("os.getcwd")
            def test_one(getcwd, a): ...

            @patch.object(os, "getcwd")
            @patch("os.listdir", autospec=True)
            def test_two(listdir, getcwd, a): ...

            @patch("os.getcwd", "/")
            @patch.object(os, "listdir", new=None)
            def test_given_new(a): ...

            @patch.dict("os.environ", {})
            @patch.multiple("os", getcwd=mock.DEFAULT)
            def test_keyword(getcwd, a): ...

            @patch("os.getcwd", new=mock.DEFAULT)
            def test_maybe_sentinel(getcwd, a): ...

            @patch(*["os.getcwd"])
            def test_unread(getcwd, a): ...
        "#;
        assert_eq!(requested(source, "test_one"), ["a"]);
        assert_eq!(requested(source, "test_two"), ["a"]);
        assert_eq!(requested(source, "test_given_new"), ["a"]);
        assert_eq!(requested(source, "test_keyword"), ["getcwd", "a"]);
        assert_eq!(
            requested(source, "test_maybe_sentinel"),
            Vec::<String>::new()
        );
        assert_eq!(requested(source, "test_unread"), Vec::<String>::new());
    }

    #[test]
    fn reads_through_a_decorator_that_gives_back_the_function() {
        let source = r#"
            from typing import Callable, TypeVar
            from unittest.mock import patch

            F = TypeVar("F")

            def passthrough(function):
                return function

            def identity(function: F) -> F:
                return function

            def replace(function: Callable[..., object]) -> Callable[..., object]:
                return function

            @passthrough
            @identity
            def test_given_back(a): ...

            @replace
            def test_replaced(a): ...

            @patch("os.getcwd")
            @identity
            def test_patch_over_identity(getcwd, a): ...

            @identity
            @patch("os.getcwd")
            def test_identity_over_patch(getcwd, a): ...
        "#;
        assert_eq!(requested(source, "test_given_back"), ["a"]);
        assert_eq!(requested(source, "test_replaced"), Vec::<String>::new());
        assert_eq!(requested(source, "test_patch_over_identity"), ["a"]);
        assert_eq!(
            requested(source, "test_identity_over_patch"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_test_method_drops_the_first_name_it_takes() {
        let source = r#"
            class TestIt:
                def test_method(self, a): ...

                @staticmethod
                def test_static(a, b): ...

                @classmethod
                def test_class(cls, a): ...

                def test_positional_only(self, /, a): ...

                def test_variadic(*args, a, b): ...
        "#;
        assert_eq!(requested(source, "TestIt.test_method"), ["a"]);
        assert_eq!(requested(source, "TestIt.test_static"), ["a", "b"]);
        assert_eq!(requested(source, "TestIt.test_class"), ["a"]);
        assert_eq!(requested(source, "TestIt.test_positional_only"), ["a"]);
        // the first name `getfuncargnames` takes is `a`, not a receiver
        assert_eq!(requested(source, "TestIt.test_variadic"), ["b"]);
    }
}
