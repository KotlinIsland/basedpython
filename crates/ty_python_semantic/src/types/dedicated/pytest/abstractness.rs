//! whether a class is abstract the way pytest asks, through `inspect.isabstract`
//!
//! pytest leaves out a class `inspect.isabstract` says is abstract (`Class.collect`, and
//! `UnitTestCase.collect` for a `unittest.TestCase`). that is true of a class under an `ABCMeta`
//! metaclass while a name of its `__abstractmethods__` remains, which `ABCMeta.__new__` computes
//! from the `__isabstractmethod__` of each value of the class's namespace, and of each name a base
//! leaves abstract as `getattr` finds it on the class:
//!
//! ```py
//! class Base(abc.ABC):
//!     @abc.abstractmethod
//!     def test_contract(self): ...
//!
//! class TestImpl(Base):            # collected: `test_contract` is concrete here
//!     def test_contract(self): ...
//! ```
//!
//! the reading never infers a member's signature or applies a decorator to it: whether pytest
//! collects a class decides whether its methods are tests, which decides the types of their
//! parameters, and a decorator applied to a method binds through the method's signature, whose
//! return type may be recovered from a body that asks that question. a decorator is read by what
//! it is: one known to give back what it is applied to (a pytest mark, `@pytest.fixture`,
//! `classmethod`, a decorator whose declared return is its argument's type) leaves the method's
//! `__isabstractmethod__` as it is, and any other by the `__isabstractmethod__` its return type
//! declares. a return type that declares none says nothing of what a decorator makes of an
//! abstract method, as a wrapper `functools.update_wrapper` makes copies the attribute. what this
//! cannot tell is undetermined

use ruff_db::parsed::parsed_module;
use ruff_python_ast::name::Name;
use ruff_python_ast::{self as ast, ExprContext};
use ty_module_resolver::{KnownModule, file_to_module};
use ty_python_core::definition::{Definition, DefinitionKind};
use ty_python_core::place_table;

use super::marks::{end_of_scope_runtime_definitions, reaching_definitions, value_definitions};
use super::{is_mark_decorator, is_pytest_fixture};
use crate::Db;
use crate::place::Place;
use crate::types::class::{ClassLiteral, StaticClassLiteral};
use crate::types::function::{FunctionDecorators, KnownFunction};
use crate::types::infer::{function_known_decorators, original_class_type};
use crate::types::{
    ClassBase, KnownClass, ProgramEnvironment, Type, binding_type, definition_expression_type,
};

/// how deep a value is followed through the names it is read from, and the decorators it is read
/// through
const DEPTH_BOUND: usize = 8;

/// what `inspect.isabstract` says of a class, or of a value's `__isabstractmethod__`
#[derive(Clone, Copy, Debug, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
pub(super) enum Abstractness {
    Concrete,
    Abstract,
    /// the checker cannot tell
    Undetermined,
}

impl Abstractness {
    /// what one of two values, either of which may be the one there, is
    fn join(self, other: Self) -> Self {
        if self == other {
            self
        } else {
            Self::Undetermined
        }
    }

    /// what a value is that is abstract when any of `parts` is, as a `property` is when one of its
    /// accessors is
    fn any(parts: impl IntoIterator<Item = Self>) -> Self {
        let mut result = Self::Concrete;
        for part in parts {
            match part {
                Self::Abstract => return Self::Abstract,
                Self::Undetermined => result = Self::Undetermined,
                Self::Concrete => {}
            }
        }
        result
    }
}

/// whether `inspect.isabstract` says the class `class` is abstract
pub(super) fn class_abstractness<'db>(db: &'db dyn Db, class: ClassLiteral<'db>) -> Abstractness {
    let Some(class) = class.as_static() else {
        return Abstractness::Undetermined;
    };
    let names = abstract_names(db, class);
    if names.undetermined {
        Abstractness::Undetermined
    } else if !names.certain.is_empty() {
        Abstractness::Abstract
    } else if !names.possible.is_empty() {
        Abstractness::Undetermined
    } else {
        Abstractness::Concrete
    }
}

/// whether the value `definition` binds is abstract as its `__isabstractmethod__` reads. a member
/// basedpython's `abstract` keyword wraps reads through to an implementation later in the MRO,
/// which this does not follow, so it is undetermined
pub(super) fn definition_abstractness<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    definition: Definition<'db>,
) -> Abstractness {
    match definition_value(db, env, definition, 0) {
        Value::Plain {
            forwards_to: Some(_),
            ..
        } => Abstractness::Undetermined,
        value => value.abstractness(),
    }
}

/// the names of a class's `__abstractmethods__`
#[derive(Debug, Default, Clone, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
struct AbstractNames {
    /// names that are certainly there
    certain: Box<[Name]>,
    /// names that may be there
    possible: Box<[Name]>,
    /// whether names the checker cannot list may be there, or the class may have no
    /// `__abstractmethods__` the way `ABCMeta` computes it
    undetermined: bool,
}

impl AbstractNames {
    fn undetermined() -> Self {
        Self {
            undetermined: true,
            ..Self::default()
        }
    }
}

/// the names `ABCMeta` puts in the `__abstractmethods__` of `class`. a class whose metaclass is
/// not `ABCMeta` has none: `getattr(base, "__abstractmethods__", set())` reads none off it
///
/// a base's abstractness is read off its own names, which may read a value assigned from a name
/// of another class. undetermined is the fixpoint's start
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _| AbstractNames::undetermined(),
    heap_size = ruff_memory_usage::heap_size,
)]
fn abstract_names<'db>(db: &'db dyn Db, class: StaticClassLiteral<'db>) -> AbstractNames {
    let _home = super::project::HomeComputation::enter("pytest::abstractness::abstract_names");
    let env = ProgramEnvironment::from_file(class.program_file(db));
    let literal = ClassLiteral::Static(class);
    let metaclass = literal.metaclass(db);
    if metaclass.is_dynamic() {
        return AbstractNames::undetermined();
    }
    if !Type::ClassLiteral(literal).is_subtype_of(
        db,
        &env,
        KnownClass::ABCMeta.to_instance(db, &env),
    ) {
        return AbstractNames::default();
    }
    if writes_abstract_methods_later(db, class) {
        return AbstractNames::undetermined();
    }

    let mro: Vec<ClassBase<'db>> = literal.iter_mro(db).collect();

    // the names each base leaves abstract, which `ABCMeta` reads as
    // `getattr(base, "__abstractmethods__", set())`, with whether one certainly lists it
    let mut inherited: Vec<(Name, bool)> = Vec::new();
    for base in mro.iter().skip(1) {
        let base = match base {
            ClassBase::Class(base) => *base,
            ClassBase::Protocol | ClassBase::Generic | ClassBase::TypedDict(_) => continue,
            ClassBase::Any | ClassBase::Dynamic(_) | ClassBase::Divergent(_) => {
                return AbstractNames::undetermined();
            }
        };
        let Some(base) = base.static_class_literal(db) else {
            return AbstractNames::undetermined();
        };
        let names = abstract_names(db, base);
        if names.undetermined {
            return AbstractNames::undetermined();
        }
        for (names, certainly) in [(&names.certain, true), (&names.possible, false)] {
            for name in names {
                match inherited.iter_mut().find(|(listed, _)| listed == name) {
                    Some((_, listed)) => *listed |= certainly,
                    None => inherited.push((name.clone(), certainly)),
                }
            }
        }
    }

    // `ABCMeta` lists a name the class's namespace binds to an abstract value, and a name a base
    // lists that `getattr` finds abstract on the class: the class's own value where it binds one,
    // else the value it inherits. a name the body may leave unbound is either
    let mut names: Vec<Name> = place_table(db, class.body_scope(db))
        .symbols()
        .map(|symbol| symbol.name().clone())
        .collect();
    for (name, _) in &inherited {
        if !names.contains(name) {
            names.push(name.clone());
        }
    }
    let mut certain: Vec<Name> = Vec::new();
    let mut possible: Vec<Name> = Vec::new();
    for name in names {
        let unbound = || match inherited.iter().find(|(listed, _)| *listed == name) {
            None => Abstractness::Concrete,
            Some((_, certainly)) => match own_slot(db, class, &name)
                .unwrap_or_else(|| getattr_from(db, &env, &mro, 1, &name))
            {
                Abstractness::Concrete => Abstractness::Concrete,
                Abstractness::Abstract if *certainly => Abstractness::Abstract,
                Abstractness::Abstract | Abstractness::Undetermined => Abstractness::Undetermined,
            },
        };
        let listed = match namespace_entry(db, &env, class, &name) {
            NamespaceEntry::Unread => Abstractness::Undetermined,
            NamespaceEntry::Read {
                value: Some(value),
                may_be_unbound: false,
            } => value.abstractness(),
            NamespaceEntry::Read {
                value: Some(value),
                may_be_unbound: true,
            } => value.abstractness().join(unbound()),
            NamespaceEntry::Read { value: None, .. } => unbound(),
        };
        match listed {
            Abstractness::Concrete => {}
            Abstractness::Abstract => certain.push(name),
            Abstractness::Undetermined => possible.push(name),
        }
    }

    AbstractNames {
        certain: certain.into_boxed_slice(),
        possible: possible.into_boxed_slice(),
        undetermined: false,
    }
}

/// whether the module that defines `class` writes the class's `__abstractmethods__` after
/// `ABCMeta` computed it (`Class.__abstractmethods__ = ...` where the class is defined), or a class
/// decorator recomputes it (`@abc.update_abstractmethods`)
fn writes_abstract_methods_later<'db>(db: &'db dyn Db, class: StaticClassLiteral<'db>) -> bool {
    let definition = class.definition(db);
    let DefinitionKind::Class(class_ref) = definition.kind(db) else {
        return true;
    };
    let module = parsed_module(db, definition.python_file(db)).load(db);
    let node = class_ref.node(&module);
    let written = format!("{}.__abstractmethods__", node.name.id);
    node.decorator_list.iter().any(|decorator| {
        matches!(
            definition_expression_type(db, definition, &decorator.expression),
            Type::FunctionLiteral(function)
                if function.name(db) == "update_abstractmethods"
                    && is_in_module(db, function.definition(db), KnownModule::Abc)
        )
    }) || place_table(db, definition.scope(db))
        .members()
        .any(|member| member.to_string() == written)
}

/// whether `definition` is in the module `module` of the standard library
fn is_in_module(db: &dyn Db, definition: Definition<'_>, module: KnownModule) -> bool {
    file_to_module(db, definition.program_file(db).resolver_file(db))
        .and_then(|found| found.known(db))
        == Some(module)
}

/// what `getattr` finds under `name` on the class whose MRO is `mro`, from its class at `start` on,
/// as its `__isabstractmethod__` reads: the value of the first class whose namespace binds the
/// name, read through what basedpython's `abstract` keyword reads through to, and nothing, which is
/// no abstract value, where none does. a class that may leave the name unbound may also pass it on
fn getattr_from<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    mro: &[ClassBase<'db>],
    start: usize,
    name: &Name,
) -> Abstractness {
    for (position, base) in mro.iter().enumerate().skip(start) {
        let base = match base {
            ClassBase::Class(base) => *base,
            ClassBase::Protocol | ClassBase::Generic | ClassBase::TypedDict(_) => continue,
            ClassBase::Any | ClassBase::Dynamic(_) | ClassBase::Divergent(_) => {
                return Abstractness::Undetermined;
            }
        };
        let Some(literal) = base.static_class_literal(db) else {
            return Abstractness::Undetermined;
        };
        if let Some(slot) = own_slot(db, literal, name) {
            return slot;
        }
        let (value, may_be_unbound) = match namespace_entry(db, env, literal, name) {
            NamespaceEntry::Unread => return Abstractness::Undetermined,
            NamespaceEntry::Read { value: None, .. } => continue,
            NamespaceEntry::Read {
                value: Some(value),
                may_be_unbound,
            } => (value, may_be_unbound),
        };
        let found = match value {
            Value::Plain {
                forwards_to: Some(member),
                ..
            } => forwarded(db, env, mro, position, literal, name, member),
            value => value.abstractness(),
        };
        return if may_be_unbound {
            found.join(getattr_from(db, env, mro, position + 1, name))
        } else {
            found
        };
    }
    Abstractness::Concrete
}

/// what the slot `class` may make under `name` is, where it may make one: `type` puts a member
/// descriptor, which isn't abstract, in the namespace of a class for each name of its `__slots__`,
/// which may be any where they aren't read
fn own_slot(db: &dyn Db, class: StaticClassLiteral<'_>, name: &Name) -> Option<Abstractness> {
    if class.has_own_slot_descriptor(db, name) {
        Some(Abstractness::Concrete)
    } else if class.has_explicit_slots(db) && class.slot_names(db).is_none() {
        Some(Abstractness::Undetermined)
    } else {
        None
    }
}

/// what `_by_abstract`, holding a member that is `member` in the namespace of `declaring`, the
/// class at `position` of `mro`, gives: the first value of the name after it in the MRO that isn't
/// abstract itself, passing over the declaring class's own ancestors, or the member it wraps where
/// there is none
fn forwarded<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    mro: &[ClassBase<'db>],
    position: usize,
    declaring: StaticClassLiteral<'db>,
    name: &Name,
    member: Abstractness,
) -> Abstractness {
    for later in &mro[position + 1..] {
        let later = match later {
            ClassBase::Class(later) => *later,
            ClassBase::Protocol | ClassBase::Generic | ClassBase::TypedDict(_) => continue,
            ClassBase::Any | ClassBase::Dynamic(_) | ClassBase::Divergent(_) => {
                return Abstractness::Undetermined;
            }
        };
        let Some(later) = later.static_class_literal(db) else {
            return Abstractness::Undetermined;
        };
        if declaring.iter_mro(db, None).any(|ancestor| {
            matches!(ancestor, ClassBase::Class(ancestor)
                if ancestor.static_class_literal(db) == Some(later))
        }) {
            continue;
        }
        match namespace_entry(db, env, later, name) {
            NamespaceEntry::Unread => return Abstractness::Undetermined,
            NamespaceEntry::Read { value: None, .. } => {}
            NamespaceEntry::Read {
                value: Some(value),
                may_be_unbound,
            } => match value.abstractness() {
                // passed over whether it is bound or not
                Abstractness::Abstract => {}
                Abstractness::Concrete if !may_be_unbound => return Abstractness::Concrete,
                Abstractness::Concrete | Abstractness::Undetermined => {
                    return Abstractness::Undetermined;
                }
            },
        }
    }
    member
}

/// what a value of a class's namespace is, as its `__isabstractmethod__` reads
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Value {
    Plain {
        abstractness: Abstractness,
        /// for a member basedpython's `abstract` keyword wraps, which is abstract in the
        /// namespace that holds it but read through to an implementation later in the MRO,
        /// what the member it wraps is
        forwards_to: Option<Abstractness>,
    },
    /// a `property`, abstract when one of its accessors is
    Property {
        getter: Abstractness,
        setter: Abstractness,
        deleter: Abstractness,
    },
}

impl Value {
    const fn plain(abstractness: Abstractness) -> Self {
        Self::Plain {
            abstractness,
            forwards_to: None,
        }
    }

    fn abstractness(self) -> Abstractness {
        match self {
            Self::Plain { abstractness, .. } => abstractness,
            Self::Property {
                getter,
                setter,
                deleter,
            } => Abstractness::any([getter, setter, deleter]),
        }
    }

    /// what one of two values, either of which may be the one there, is
    fn join(self, other: Self) -> Self {
        if self == other {
            self
        } else {
            Self::plain(self.abstractness().join(other.abstractness()))
        }
    }
}

/// what the namespace of a class holds under a name once its body has run
enum NamespaceEntry {
    /// what may bind it is not read
    Unread,
    Read {
        /// the value its bindings may give it, `None` where none does
        value: Option<Value>,
        /// whether the body may leave it unbound
        may_be_unbound: bool,
    },
}

fn namespace_entry<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
    name: &Name,
) -> NamespaceEntry {
    let scope = class.body_scope(db);
    let Some((definitions, may_be_unbound)) = end_of_scope_runtime_definitions(db, scope, name)
    else {
        return NamespaceEntry::Unread;
    };
    NamespaceEntry::Read {
        value: definitions
            .iter()
            .map(|definition| definition_value(db, env, *definition, 0))
            .reduce(Value::join),
        may_be_unbound: may_be_unbound || definitions.is_empty(),
    }
}

/// the value `definition` binds, as its `__isabstractmethod__` reads
fn definition_value<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    definition: Definition<'db>,
    depth: usize,
) -> Value {
    if depth > DEPTH_BOUND {
        return Value::plain(Abstractness::Undetermined);
    }
    match definition.kind(db) {
        DefinitionKind::Function(_) => function_value(db, env, definition, depth),
        DefinitionKind::Class(_) => class_value(db, env, definition, depth),
        DefinitionKind::Assignment(assignment) => {
            let module = parsed_module(db, definition.python_file(db)).load(db);
            if assignment.unpack().is_some() {
                return type_value(db, env, binding_type(db, definition));
            }
            assigned_value(db, env, definition, assignment.value(&module), depth)
        }
        // an imported name holds what the module it is imported from binds
        DefinitionKind::ImportFrom(_) => match value_definitions(db, definition) {
            Some(definitions) if !definitions.is_empty() => definitions
                .iter()
                .map(|definition| definition_value(db, env, *definition, depth + 1))
                .reduce(Value::join)
                .unwrap_or(Value::plain(Abstractness::Undetermined)),
            _ => Value::plain(Abstractness::Undetermined),
        },
        DefinitionKind::AnnotatedAssignment(assignment) => {
            let module = parsed_module(db, definition.python_file(db)).load(db);
            match assignment.value(&module) {
                Some(value) => assigned_value(db, env, definition, value, depth),
                None => Value::plain(Abstractness::Undetermined),
            }
        }
        _ => type_value(db, env, binding_type(db, definition)),
    }
}

/// the value `value`, assigned by `definition`, is: a name's by what it is read from, and anything
/// else by its type
fn assigned_value<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    definition: Definition<'db>,
    value: &ast::Expr,
    depth: usize,
) -> Value {
    if depth > DEPTH_BOUND {
        return Value::plain(Abstractness::Undetermined);
    }
    let type_of =
        |expression: &ast::Expr| Some(definition_expression_type(db, definition, expression));
    match value {
        ast::Expr::Name(name) => {
            match reaching_definitions(db, definition.program_file(db), name) {
                Some(definitions) => definitions
                    .iter()
                    .map(|definition| definition_value(db, env, *definition, depth + 1))
                    .reduce(Value::join)
                    .unwrap_or(Value::plain(Abstractness::Undetermined)),
                None => Value::plain(Abstractness::Undetermined),
            }
        }
        // `property(fget, fset, fdel)`, abstract when one of its accessors is
        ast::Expr::Call(call)
            if matches!(type_of(&call.func), Some(Type::ClassLiteral(class))
                if class.is_known(db, KnownClass::Property)) =>
        {
            if call.arguments.args.iter().any(ast::Expr::is_starred_expr)
                || call
                    .arguments
                    .keywords
                    .iter()
                    .any(|keyword| keyword.arg.is_none())
            {
                return Value::plain(Abstractness::Undetermined);
            }
            let accessor = |name: &str, position: usize| {
                call.arguments.find_argument_value(name, position).map_or(
                    Abstractness::Concrete,
                    |accessor| {
                        assigned_value(db, env, definition, accessor, depth + 1).abstractness()
                    },
                )
            };
            Value::Property {
                getter: accessor("fget", 0),
                setter: accessor("fset", 1),
                deleter: accessor("fdel", 2),
            }
        }
        // `functools.update_wrapper(wrapper, wrapped)` updates the `__dict__` of `wrapper` with the
        // one of `wrapped`
        ast::Expr::Call(call)
            if type_of(&call.func)
                .is_some_and(|callee| is_functools_function(db, callee, "update_wrapper")) =>
        {
            let wrapper = call
                .arguments
                .find_argument_value("wrapper", 0)
                .map_or(Abstractness::Undetermined, |wrapper| {
                    assigned_value(db, env, definition, wrapper, depth + 1).abstractness()
                });
            let wrapped = wrapped_argument(db, env, definition, &call.arguments, 1, depth);
            Value::plain(updated_abstractness(wrapper, wrapped))
        }
        // a call given one value, as `abstractmethod(f)`, applies what it calls to it as a
        // decorator does
        ast::Expr::Call(call)
            if call.arguments.keywords.is_empty()
                && let [argument] = &*call.arguments.args
                && !argument.is_starred_expr() =>
        {
            let argument = assigned_value(db, env, definition, argument, depth + 1);
            decorated_value(
                db,
                env,
                definition,
                &call.func,
                argument,
                depth + 1,
                &type_of,
            )
        }
        value => type_value(db, env, definition_expression_type(db, definition, value)),
    }
}

/// the value of a type, as its `__isabstractmethod__` reads: a function's by its `@abstractmethod`
/// and a property's by its accessors, which the checker records on them, and anything else by the
/// attribute its type declares
fn type_value<'db>(db: &'db dyn Db, env: &ProgramEnvironment<'db>, ty: Type<'db>) -> Value {
    match ty {
        Type::FunctionLiteral(function) => Value::plain(
            if function.has_known_decorator(db, FunctionDecorators::ABSTRACT_METHOD) {
                Abstractness::Abstract
            } else {
                Abstractness::Concrete
            },
        ),
        Type::BoundMethod(method) => match method.function(db) {
            Some(function) => type_value(db, env, Type::FunctionLiteral(function)),
            None => Value::plain(Abstractness::Undetermined),
        },
        Type::PropertyInstance(property) => {
            let accessor = |accessor: Option<Type<'db>>| {
                accessor.map_or(Abstractness::Concrete, |accessor| {
                    type_value(db, env, accessor).abstractness()
                })
            };
            Value::Property {
                getter: accessor(property.getter(db)),
                setter: accessor(property.setter(db)),
                deleter: accessor(property.deleter(db)),
            }
        }
        // a wrapper `functools.update_wrapper` made may hold the `__isabstractmethod__` of what it
        // wraps, which its type doesn't say
        ty if is_functools_wrapper(db, env, ty) => Value::plain(Abstractness::Undetermined),
        ty => Value::plain(type_abstractness(db, env, ty)),
    }
}

/// the value the `def` `definition` binds, its decorators applied innermost first, each read by
/// what it is known to give back
fn function_value<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    definition: Definition<'db>,
    depth: usize,
) -> Value {
    let DefinitionKind::Function(function_ref) = definition.kind(db) else {
        return Value::plain(Abstractness::Undetermined);
    };
    let file = definition.program_file(db).file(db);
    let module = parsed_module(db, definition.python_file(db)).load(db);
    let function = function_ref.node(&module);
    let types = function_known_decorators(db, definition);
    let decorators = if function.is_trailing_lambda {
        &[][..]
    } else {
        &function.decorator_list[..]
    };
    // basedpython's `abstract` keyword puts `abstractmethod` on the function, under every other
    // decorator, and outside a stub wraps the member they make in `_by_abstract`, which is
    // abstract itself and reads through to an implementation later in the MRO
    let is_modifier = |decorator: &ast::Decorator| {
        matches!(&decorator.expression, ast::Expr::Name(name)
            if name.ctx == ExprContext::Invalid && file.source_type(db).is_basedpython())
    };
    let is_abstract = decorators.iter().any(|decorator| {
        is_modifier(decorator)
            && matches!(&decorator.expression, ast::Expr::Name(name) if name.id == "abstract")
    });
    let forwards = is_abstract && !file.is_stub(db);
    let mut value = Value::plain(if is_abstract {
        Abstractness::Abstract
    } else {
        Abstractness::Concrete
    });
    for decorator in decorators.iter().rev() {
        // the other modifiers of a `def` lower to decorators that give back what they are given,
        // or to none
        if is_modifier(decorator) {
            continue;
        }
        value = decorated_value(
            db,
            env,
            definition,
            &decorator.expression,
            value,
            depth,
            &|expression| types.expression_type(expression),
        );
    }
    if forwards {
        Value::Plain {
            abstractness: Abstractness::Abstract,
            forwards_to: Some(value.abstractness()),
        }
    } else {
        value
    }
}

/// the value the `class` statement `definition` binds, its decorators applied innermost first, as
/// those of a `def` are: `abstractmethod` sets `__isabstractmethod__` on a class as on anything
fn class_value<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    definition: Definition<'db>,
    depth: usize,
) -> Value {
    let DefinitionKind::Class(class_ref) = definition.kind(db) else {
        return Value::plain(Abstractness::Undetermined);
    };
    let Some(class) = original_class_type(db, definition) else {
        return Value::plain(Abstractness::Undetermined);
    };
    let file = definition.program_file(db).file(db);
    let module = parsed_module(db, definition.python_file(db)).load(db);
    let mut value = Value::plain(type_abstractness(db, env, Type::ClassLiteral(class)));
    for decorator in class_ref.node(&module).decorator_list.iter().rev() {
        // a modifier of a `.by` class lowers to a decorator that gives back what it is given, or
        // to none
        if matches!(&decorator.expression, ast::Expr::Name(name)
            if name.ctx == ExprContext::Invalid && file.source_type(db).is_basedpython())
        {
            continue;
        }
        // `basedpython_extensions.abstract` marks a function, and gives a class back as it is
        if definition_expression_type(db, definition, &decorator.expression)
            .as_function_literal()
            .is_some_and(|function| function.is_known(db, KnownFunction::Abstract))
        {
            continue;
        }
        value = decorated_value(
            db,
            env,
            definition,
            &decorator.expression,
            value,
            depth,
            &|expression| Some(definition_expression_type(db, definition, expression)),
        );
    }
    value
}

/// what `decorator`, written in the scope of `definition`, gives back when it is applied to a
/// value that is `value`, as a decorator or called with it, without applying it
fn decorated_value<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    definition: Definition<'db>,
    decorator: &ast::Expr,
    value: Value,
    depth: usize,
    type_of: &dyn Fn(&ast::Expr) -> Option<Type<'db>>,
) -> Value {
    // `@name.setter`, `@name.getter` and `@name.deleter` copy the property `name` holds with one
    // accessor replaced
    if let ast::Expr::Attribute(attribute) = decorator
        && let ast::Expr::Name(held) = &*attribute.value
        && let accessor @ ("setter" | "getter" | "deleter") = attribute.attr.as_str()
        && let Some(properties) = reaching_definitions(db, definition.program_file(db), held)
        && let Some(Value::Property {
            getter,
            setter,
            deleter,
        }) = properties
            .iter()
            .map(|property| definition_value(db, env, *property, depth + 1))
            .reduce(Value::join)
    {
        let replaced = value.abstractness();
        return match accessor {
            "getter" => Value::Property {
                getter: replaced,
                setter,
                deleter,
            },
            "setter" => Value::Property {
                getter,
                setter: replaced,
                deleter,
            },
            _ => Value::Property {
                getter,
                setter,
                deleter: replaced,
            },
        };
    }

    let Some(decorator_type) = type_of(decorator) else {
        return Value::plain(Abstractness::Undetermined);
    };
    match decorator_type {
        Type::FunctionLiteral(function)
            if matches!(
                function.known(db),
                Some(KnownFunction::AbstractMethod | KnownFunction::Abstract)
            ) =>
        {
            return Value::plain(Abstractness::Abstract);
        }
        Type::ClassLiteral(class)
            if class.is_known(db, KnownClass::Classmethod)
                || class.is_known(db, KnownClass::Staticmethod) =>
        {
            return value;
        }
        Type::ClassLiteral(class) if class.is_known(db, KnownClass::Property) => {
            return Value::Property {
                getter: value.abstractness(),
                setter: Abstractness::Concrete,
                deleter: Abstractness::Concrete,
            };
        }
        // `abc`'s deprecated decorators declare `__isabstractmethod__ = True` on the class or set
        // it on the callable they wrap
        Type::ClassLiteral(class)
            if matches!(
                class.name(db).as_str(),
                "abstractproperty" | "abstractclassmethod" | "abstractstaticmethod"
            ) && class
                .as_static()
                .is_some_and(|class| is_in_module(db, class.definition(db), KnownModule::Abc)) =>
        {
            return Value::plain(Abstractness::Abstract);
        }
        // `functools.cached_property` has no `__isabstractmethod__`
        Type::ClassLiteral(class)
            if class.name(db).as_str() == "cached_property"
                && class.as_static().is_some_and(|class| {
                    is_in_module(db, class.definition(db), KnownModule::Functools)
                }) =>
        {
            return Value::plain(Abstractness::Concrete);
        }
        _ => {}
    }
    // a mark stores itself on what it decorates and gives it back (`MarkDecorator.__call__`), and
    // `@pytest.fixture` copies the function's `__isabstractmethod__` onto the fixture it makes,
    // through `functools.update_wrapper`
    let callee = match decorator {
        ast::Expr::Call(call) => type_of(&call.func),
        _ => Some(decorator_type),
    };
    // `@functools.wraps(wrapped)` updates the `__dict__` of what it decorates with the one of
    // `wrapped`
    if let ast::Expr::Call(call) = decorator
        && callee.is_some_and(|callee| is_functools_function(db, callee, "wraps"))
    {
        let wrapped = wrapped_argument(db, env, definition, &call.arguments, 0, depth);
        return Value::plain(updated_abstractness(value.abstractness(), wrapped));
    }
    if is_mark_decorator(db, env, decorator_type)
        || callee.is_some_and(|callee| is_pytest_fixture(db, callee))
        || returns_its_argument(db, decorator_type)
    {
        return value;
    }
    Value::plain(returned_abstractness(
        db,
        env,
        decorator_type,
        value.abstractness(),
        depth,
    ))
}

/// whether `ty` is the function `name` of `functools`
fn is_functools_function(db: &dyn Db, ty: Type<'_>, name: &str) -> bool {
    matches!(ty, Type::FunctionLiteral(function)
        if function.name(db) == name
            && is_in_module(db, function.definition(db), KnownModule::Functools))
}

/// what the `wrapped` argument of a call to `functools.wraps` or `functools.update_wrapper`,
/// written in the scope of `definition`, at `position` of `arguments`, is
fn wrapped_argument<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    definition: Definition<'db>,
    arguments: &ast::Arguments,
    position: usize,
    depth: usize,
) -> Abstractness {
    if arguments.args.iter().any(ast::Expr::is_starred_expr)
        || arguments
            .keywords
            .iter()
            .any(|keyword| keyword.arg.is_none())
    {
        return Abstractness::Undetermined;
    }
    match arguments.find_argument_value("wrapped", position) {
        Some(wrapped) => assigned_value(db, env, definition, wrapped, depth + 1).abstractness(),
        None => Abstractness::Undetermined,
    }
}

/// the `__isabstractmethod__` of a function that is `wrapper` once `functools.update_wrapper` has
/// updated its `__dict__` with the one of a value that is `wrapped`: `abstractmethod` sets the
/// attribute in the `__dict__` of what it marks, which is copied, while a value that isn't abstract
/// may hold `__isabstractmethod__ = False` there or nothing
fn updated_abstractness(wrapper: Abstractness, wrapped: Abstractness) -> Abstractness {
    match (wrapped, wrapper) {
        (Abstractness::Abstract, _) => Abstractness::Abstract,
        (Abstractness::Concrete, Abstractness::Concrete) => Abstractness::Concrete,
        _ => Abstractness::Undetermined,
    }
}

/// whether `ty` is an instance of a wrapper `functools.update_wrapper` makes for `functools.wraps`,
/// `functools.cache` or `functools.lru_cache`
fn is_functools_wrapper<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> bool {
    let Type::NominalInstance(instance) = ty else {
        return false;
    };
    instance
        .class(db, env)
        .class_literal(db)
        .as_static()
        .is_some_and(|class| {
            matches!(class.name(db).as_str(), "_Wrapped" | "_lru_cache_wrapper")
                && is_in_module(db, class.definition(db), KnownModule::Functools)
        })
}

/// whether every overload of `decorator` returns the type of its first positional parameter, a
/// type variable it solves from it, so that it gives back a value of the very type it is given
fn returns_its_argument<'db>(db: &'db dyn Db, decorator: Type<'db>) -> bool {
    let signatures = match decorator {
        Type::FunctionLiteral(function) => function.signature(db),
        Type::Callable(callable) => callable.signatures(db),
        _ => return false,
    };
    signatures.iter().all(|signature| {
        let Type::TypeVar(variable) = signature.return_ty else {
            return false;
        };
        signature
            .generic_context
            .is_some_and(|context| context.contains(db, variable.identity(db)))
            && signature
                .parameters()
                .get_positional(0)
                .is_some_and(|parameter| parameter.annotated_type() == signature.return_ty)
    })
}

/// the `__isabstractmethod__` of what `decorator`, written in the scope of `definition`, returns
/// when it is applied to a value that is `given`, read off the return type it declares or the
/// checker infers for it
///
/// a wrapper `functools.update_wrapper` makes copies the `__dict__` of what it wraps, and with it
/// an `__isabstractmethod__` that `abstractmethod` set there: the wrappers of `functools.wraps`,
/// `functools.cache` and `functools.lru_cache` are as what they are given. a return type that
/// declares no `__isabstractmethod__` may still be such a wrapper, so it says nothing of a value
/// made from an abstract one
fn returned_abstractness<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    decorator: Type<'db>,
    given: Abstractness,
    depth: usize,
) -> Abstractness {
    if depth > DEPTH_BOUND {
        return Abstractness::Undetermined;
    }
    let returned: Vec<Type<'db>> = match decorator {
        Type::FunctionLiteral(function) => function
            .signature(db)
            .iter()
            .map(|signature| signature.return_ty)
            .collect(),
        Type::BoundMethod(method) => match method.function(db) {
            Some(function) => function
                .signature(db)
                .iter()
                .map(|signature| signature.return_ty)
                .collect(),
            None => return Abstractness::Undetermined,
        },
        Type::Callable(callable) => callable
            .signatures(db)
            .iter()
            .map(|signature| signature.return_ty)
            .collect(),
        Type::ClassLiteral(_) => match decorator.to_instance_approximation(db, env) {
            Some(instance) => vec![instance],
            None => return Abstractness::Undetermined,
        },
        Type::NominalInstance(_) => {
            return match decorator.member(db, env, "__call__").place {
                Place::Defined(call) => returned_abstractness(db, env, call.ty, given, depth + 1),
                Place::Undefined => Abstractness::Undetermined,
            };
        }
        _ => return Abstractness::Undetermined,
    };
    returned
        .into_iter()
        .map(|ty| {
            if is_functools_wrapper(db, env, ty) {
                return given;
            }
            match declared_abstractness(db, env, ty) {
                Declared::Declares(abstractness) => abstractness,
                Declared::Nothing => match given {
                    Abstractness::Concrete => Abstractness::Concrete,
                    Abstractness::Abstract | Abstractness::Undetermined => {
                        Abstractness::Undetermined
                    }
                },
            }
        })
        .reduce(Abstractness::join)
        .unwrap_or(Abstractness::Undetermined)
}

/// what a type says of the `__isabstractmethod__` of its values
enum Declared {
    /// it declares the attribute, which is so
    Declares(Abstractness),
    /// it declares no such attribute
    Nothing,
}

/// the `__isabstractmethod__` a value of type `ty` declares: `Literal[True]` is abstract,
/// `Literal[False]` concrete, and anything else undetermined
fn declared_abstractness<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> Declared {
    if ty.is_dynamic() || ty.has_typevar(db, env) {
        return Declared::Declares(Abstractness::Undetermined);
    }
    match ty.member(db, env, "__isabstractmethod__").place {
        Place::Undefined => Declared::Nothing,
        Place::Defined(defined) if defined.is_definitely_defined() => {
            Declared::Declares(match defined.ty.as_bool_literal() {
                Some(true) => Abstractness::Abstract,
                Some(false) => Abstractness::Concrete,
                None => Abstractness::Undetermined,
            })
        }
        Place::Defined(_) => Declared::Declares(Abstractness::Undetermined),
    }
}

/// the abstractness of a value of type `ty`, whose `__isabstractmethod__` is missing where its type
/// declares none
fn type_abstractness<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> Abstractness {
    match declared_abstractness(db, env, ty) {
        Declared::Declares(abstractness) => abstractness,
        Declared::Nothing => Abstractness::Concrete,
    }
}
