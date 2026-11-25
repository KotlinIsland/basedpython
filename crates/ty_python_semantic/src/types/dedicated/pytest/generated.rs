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
//! it without naming it, may parametrize through it, and leaves the hook able to supply any name
//!
//! reading `metafunc.definition` or `metafunc.config`, and passing what they hold on, is taken to
//! supply nothing either. this is an assumption: through private api the test's item can add to its
//! fixture table (`_fixtureinfo.name2fixturedefs`) and the configuration can register a plugin
//! (`pluginmanager.register`). but every other hook that receives an item or the configuration has
//! the same powers, and the model reads none of them as supplying fixtures

use ruff_db::parsed::parsed_module;
use ruff_python_ast::name::Name;
use ruff_python_ast::visitor::{Visitor, walk_expr};
use ruff_python_ast::{self as ast};
use ty_module_resolver::file_to_module;
use ty_python_core::ProgramFile;
use ty_python_core::definition::{Definition, DefinitionKind};

use ty_python_core::{place_table, use_def_map};

use super::parametrize_names;
use crate::Db;
use crate::place::definitions::{DefinitionResolution, definitions_for_module_global};
use crate::types::infer::function_known_decorators;
use crate::types::{ClassBase, ClassLiteral, ProgramEnvironment, Type, may_exist_at_runtime};

/// the name pytest and pluggy call the hook by
const HOOK: &str = "pytest_generate_tests";

/// the argument pluggy passes the hook, by the name of its parameter
const METAFUNC: &str = "metafunc";

/// the attributes of `metafunc` a hook may read, and pass on, without supplying a name (see the
/// module docs)
const SUPPLYING_NOTHING: [&str; 3] = ["fixturenames", "definition", "config"];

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
    if !super::plugins::binds_symbol(db, file, HOOK) {
        return None;
    }
    let Some(resolution) = definitions_for_module_global(db, file, HOOK) else {
        return Some(GeneratedArguments::Any);
    };
    let mut names: Vec<Name> = Vec::new();
    for &definition in resolution.definitions() {
        if !may_exist_at_runtime(db, definition) {
            continue;
        }
        match hook_arguments(db, definition) {
            GeneratedArguments::Names(supplied) => {
                for name in supplied {
                    if !names.contains(&name) {
                        names.push(name);
                    }
                }
            }
            GeneratedArguments::Any => return Some(GeneratedArguments::Any),
        }
    }
    Some(GeneratedArguments::Names(names.into_boxed_slice()))
}

/// the arguments the `pytest_generate_tests` method of `class` may supply to the tests collected
/// from it, or `None` when it has none
///
/// pytest calls it on an instance of the class, so it is the first one the class's hierarchy binds,
/// and a base that is not statically known may bind it
pub(super) fn class_generated_arguments<'db>(
    db: &'db dyn Db,
    class: ClassLiteral<'db>,
) -> Option<GeneratedArguments> {
    for base in class.iter_mro(db) {
        let base = match base {
            ClassBase::Class(base) if base.is_object(db) => continue,
            ClassBase::Class(base) => base,
            ClassBase::Protocol | ClassBase::Generic | ClassBase::TypedDict(_) => continue,
            ClassBase::Any | ClassBase::Dynamic(_) | ClassBase::Divergent(_) => {
                return Some(GeneratedArguments::Any);
            }
        };
        let Some((base, _)) = base.static_class_literal(db) else {
            return Some(GeneratedArguments::Any);
        };
        let body = base.body_scope(db);
        let table = place_table(db, body);
        let Some(symbol) = table
            .symbol_id(HOOK)
            .filter(|symbol| table.symbol(*symbol).is_bound())
        else {
            continue;
        };
        let resolution = DefinitionResolution::from_bindings(
            db,
            use_def_map(db, body).end_of_scope_symbol_bindings(symbol),
        );
        let mut names: Vec<Name> = Vec::new();
        for &definition in resolution.definitions() {
            match hook_arguments(db, definition) {
                GeneratedArguments::Names(supplied) => {
                    for name in supplied {
                        if !names.contains(&name) {
                            names.push(name);
                        }
                    }
                }
                GeneratedArguments::Any => return Some(GeneratedArguments::Any),
            }
        }
        return Some(GeneratedArguments::Names(names.into_boxed_slice()));
    }
    None
}

/// the arguments one binding of the hook may supply
fn hook_arguments<'db>(db: &'db dyn Db, definition: Definition<'db>) -> GeneratedArguments {
    let DefinitionKind::Function(function) = definition.kind(db) else {
        return GeneratedArguments::Any;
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
        return GeneratedArguments::Any;
    }

    // pluggy passes `metafunc` to the parameter of that name; a variadic one may take it too
    let parameters = &function.parameters;
    if parameters.vararg.is_some() || parameters.kwarg.is_some() {
        return GeneratedArguments::Any;
    }
    let Some(metafunc) = parameters
        .iter_non_variadic_params()
        .find(|parameter| parameter.parameter.name.as_str() == METAFUNC)
    else {
        return GeneratedArguments::Names(Box::default());
    };
    // a `context` parameter is passed to the calls that ask for one without being named, and a
    // destructuring one reads attributes of what it receives
    if metafunc.parameter.is_context || metafunc.parameter.pattern.is_some() {
        return GeneratedArguments::Any;
    }

    let mut visitor = HookBody::default();
    visitor.visit_body(&function.body);
    if visitor.any {
        GeneratedArguments::Any
    } else {
        GeneratedArguments::Names(visitor.names.into_boxed_slice())
    }
}

/// collects the names a hook's body parametrizes directly, and whether `metafunc` may reach
/// anything else
#[derive(Default)]
struct HookBody {
    names: Vec<Name>,
    any: bool,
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

impl<'ast> Visitor<'ast> for HookBody {
    fn visit_expr(&mut self, expression: &'ast ast::Expr) {
        match expression {
            ast::Expr::Call(call)
                if let ast::Expr::Attribute(method) = call.func.as_ref()
                    && method.attr.as_str() == "parametrize"
                    && is_metafunc(&method.value) =>
            {
                self.parametrize(&call.arguments);
                self.visit_arguments(&call.arguments);
            }
            ast::Expr::Attribute(attribute)
                if SUPPLYING_NOTHING.contains(&attribute.attr.as_str())
                    && attribute.ctx.is_load()
                    && is_metafunc(&attribute.value) => {}
            ast::Expr::Name(name)
                if matches!(
                    name.id.as_str(),
                    METAFUNC | "locals" | "vars" | "eval" | "exec"
                ) =>
            {
                self.any = true;
            }
            expression => walk_expr(self, expression),
        }
    }
}
