//! the parameters pytest fills from fixtures
//!
//! pytest asks the fixtures for the names `getfuncargnames` (`_pytest/compat.py`) reads off
//! `inspect.signature` of the function it holds: the parameters that can be passed by keyword and
//! have no default, less the receiver of a method. a decorator stands between the `def` and the
//! function pytest holds, so the parameters are read off the `def` only where every decorator is
//! known to leave pytest a signature with the same parameters

use ruff_db::parsed::parsed_module;
use ruff_python_ast::name::Name;
use ruff_python_ast::{self as ast};
use ty_python_core::scope::ScopeKind;
use ty_python_core::semantic_index;

use super::{is_mark_generator, is_pytest_fixture};
use crate::Db;
use crate::types::dedicated::role::{FunctionFrameworkRole, function_framework_role};
use crate::types::infer::{FunctionDecoratorInference, function_known_decorators};
use crate::types::{FunctionType, KnownClass, ProgramEnvironment, Type};

/// the names pytest certainly asks the fixtures for when it calls `function`, a test or a
/// fixture, in the order of its parameters
///
/// a parameter left out is either not filled from a fixture, or not known to be. none is known
/// where a decorator may change the signature pytest reads
#[salsa::tracked(
    returns(deref),
    cycle_initial = |_, _, _, _| Box::default(),
    heap_size = ruff_memory_usage::heap_size,
)]
pub(in crate::types) fn requested_fixture_names<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
) -> Box<[Name]> {
    let Some(role) = function_framework_role(db, function) else {
        return Box::default();
    };
    let definition = function.definition(db);
    let module = parsed_module(db, function.python_file(db)).load(db);
    let node = function.node(db, function.file(db), &module);
    let decorators = Decorators {
        db,
        env: &ProgramEnvironment::from_file(function.program_file(db)),
        types: function_known_decorators(db, definition),
    };

    let index = semantic_index(db, definition.program_file(db));
    let enclosing_class = match index.scope(definition.file_scope(db)).kind() {
        ScopeKind::Module => None,
        ScopeKind::Class => index
            .scope(definition.file_scope(db))
            .node()
            .as_class()
            .map(|class| index.expect_single_definition(class)),
        _ => return Box::default(),
    };

    let (wrapping, receiver) = match role {
        FunctionFrameworkRole::PytestTest => {
            let Some(wrapping) = decorators.wrapping(&node.decorator_list) else {
                return Box::default();
            };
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
            let Some(position) = node.decorator_list.iter().position(|decorator| {
                let callee = match &decorator.expression {
                    ast::Expr::Call(call) => call.func.as_ref(),
                    expression => expression,
                };
                decorators
                    .types
                    .expression_type(callee)
                    .is_some_and(|callee| is_pytest_fixture(db, callee))
            }) else {
                return Box::default();
            };
            let (above, below) = node.decorator_list.split_at(position);
            let Some(wrapping) = decorators.wrapping(&below[1..]) else {
                return Box::default();
            };
            // pytest reads the fixture off its module, or off an instance of its class, and calls
            // the function the fixture decorator was applied to, bound to that instance. a
            // `staticmethod` above the fixture decorator gives back the fixture unbound
            let unbound_above = match decorators.above_fixture(above) {
                Some(unbound) => unbound,
                None => return Box::default(),
            };
            let receiver = match (enclosing_class, wrapping.descriptor) {
                // a module's attribute is never bound, and pytest does not take a `staticmethod`
                // in a module for the fixture it holds
                (None, None) if !unbound_above => Receiver::None,
                (None, _) => return Box::default(),
                (Some(_), _) if unbound_above => {
                    if wrapping.descriptor.is_some() {
                        return Box::default();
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
        FunctionFrameworkRole::Composable => return Box::default(),
    };

    let parameters = &node.parameters;
    // a `.by` module's destructuring or `context` parameter is lowered to a parameter of the
    // transpiler's choosing
    if parameters
        .iter()
        .map(ast::AnyParameterRef::as_parameter)
        .any(|parameter| parameter.pattern.is_some() || parameter.is_context)
    {
        return Box::default();
    }

    let mut names: Vec<&ast::ParameterWithDefault> = parameters
        .args
        .iter()
        .chain(&parameters.kwonlyargs)
        .filter(|parameter| parameter.default.is_none())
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
                if let Some(first) = parameters.args.first() {
                    names.retain(|parameter| !std::ptr::eq(*parameter, first));
                } else if parameters.vararg.is_none() {
                    // `inspect.signature` refuses a method with no positional parameter, and pytest
                    // fails to collect it
                    return Box::default();
                }
            }
        }
    }
    let supplied = wrapping.patched.min(names.len());
    names
        .into_iter()
        .skip(supplied)
        .map(|parameter| parameter.parameter.name.id.clone())
        .collect()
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

struct Decorators<'a, 'db> {
    db: &'db dyn Db,
    env: &'a ProgramEnvironment<'db>,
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
        for decorator in decorators.iter().rev() {
            if self.is_mark(decorator) {
                // a mark stores itself on the function and gives it back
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
                _ => return None,
            }
        }
        Some(wrapping)
    }

    /// whether the decorators above the fixture decorator, outermost first, leave pytest the
    /// fixture: `Some(true)` when they leave it unbound, `None` when they may not leave it at all
    fn above_fixture(&self, decorators: &[ast::Decorator]) -> Option<bool> {
        let mut unbound = false;
        for decorator in decorators.iter().rev() {
            if self.is_mark(decorator) {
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

    fn decorator_type(&self, decorator: &ast::Decorator) -> Option<Type<'db>> {
        self.types.expression_type(&decorator.expression)
    }

    /// whether `decorator` is a pytest mark, `pytest.mark.<name>` called or not
    fn is_mark(&self, decorator: &ast::Decorator) -> bool {
        let callee = match &decorator.expression {
            ast::Expr::Call(call) => call.func.as_ref(),
            expression => expression,
        };
        callee.as_attribute_expr().is_some_and(|mark| {
            self.types
                .expression_type(mark.value.as_ref())
                .is_some_and(|generator| is_mark_generator(self.db, self.env, generator))
        })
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
        let definition = index.expect_single_definition(function);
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
}
