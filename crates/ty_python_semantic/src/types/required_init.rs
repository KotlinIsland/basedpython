//! basedpython: `required init`, a class's promise that every subclass can be built with its
//! constructor's arguments
//!
//! a constructor is exempt from the override check: a subclass's takes what that subclass
//! needs. that leaves every call that builds through a class it can't name statically
//! unsound — `t(...)` for a `t: type[A]`, `type(a)(...)`, `cls(...)`, and `replace(a, ...)`,
//! which is `type(a)(...)` with the defaults read off `a`:
//!
//! ```python
//! @dataclass(frozen=True)
//! class A:
//!     a: int
//!
//! @dataclass(frozen=True)
//! class B(A):
//!     a: bool
//!
//! replace(cast(A, B(True)), a=2)  # a `B` holding `2`
//! ```
//!
//! a class marked `@required_init` (or whose `init(...)` is `required`) takes that exemption
//! away from every class below it: each must accept whatever the marked class's constructor
//! accepts. "constructor" is the whole signature ty derives from the metaclass `__call__`,
//! `__new__` and `__init__` together, and a dataclass's is the one its fields synthesize, so its
//! `__replace__` follows

use ruff_db::diagnostic::{Annotation, Diagnostic};
use ruff_python_ast::{self as ast, name::Name};
use ruff_text_size::Ranged;
use rustc_hash::FxHashSet;
use ty_python_core::{definition::DefinitionKind, semantic_index};

use crate::Db;
use crate::types::callable::{CallableType, CallableTypes};
use crate::types::context::InferContext;
use crate::types::diagnostic::{INCOMPATIBLE_CONSTRUCTOR_OVERRIDE, INVALID_REQUIRED_INIT};
use crate::types::enums::is_enum_class_by_inheritance;
use crate::types::function::{FunctionDecorators, FunctionType, KnownFunction};
use crate::types::generics::GenericContext;
use crate::types::member::class_member;
use crate::types::signatures::{CallableSignature, Parameter, Signature};
use crate::types::subclass_of::SubclassOfInner;
use crate::types::{
    ClassBase, ClassType, ProgramEnvironment, StaticClassLiteral, SubclassOfType, Type,
};

/// whether `class` itself makes the promise: it is marked, and is a class a promise can be made
/// for (see [`unbindable_kind`])
///
/// only the class that makes the promise answers `true`. whether the promise binds the classes
/// below it is [`holds_promise`], which also rules out a promise no subclass could keep
#[salsa::tracked(returns(copy), cycle_initial=|_, _, _, _| false, heap_size=ruff_memory_usage::heap_size)]
fn makes_required_init<'db>(db: &'db dyn Db, class: StaticClassLiteral<'db>) -> bool {
    is_marked(db, class) && unbindable_kind(db, class).is_none()
}

/// whether `class` is decorated `@required_init`, or its own `__init__` or `__new__` is (the
/// `required` keyword in a `.by` file)
fn is_marked<'db>(db: &'db dyn Db, class: StaticClassLiteral<'db>) -> bool {
    class
        .known_function_decorators(db)
        .any(|decorator| decorator == KnownFunction::RequiredInit)
        || marked_constructor(db, class).is_some()
}

/// what `class` is, where its subclasses aren't built through `type[...]` of it, so it can't
/// promise what they are built with: a protocol, whose implementations needn't subclass it at
/// all, a `TypedDict`, which is never a class at runtime, and an enum, which a call looks a
/// member up in
fn unbindable_kind<'db>(db: &'db dyn Db, class: StaticClassLiteral<'db>) -> Option<&'static str> {
    let env = &ProgramEnvironment::from_file(class.program_file(db));
    if class.is_protocol(db) {
        Some("a protocol")
    } else if class.is_typed_dict(db) {
        Some("a `TypedDict`")
    } else if is_enum_class_by_inheritance(db, env, class) {
        Some("an enum")
    } else {
        None
    }
}

/// whether `class` is bound by a promise: it holds one, or an ancestor of it does
///
/// a class bound by one is built through `type[...]` of its own type, so its constructor's
/// parameters are positions its type parameters are written into, and count in its variance
#[salsa::tracked(returns(copy), cycle_initial=|_, _, _, _| false, heap_size=ruff_memory_usage::heap_size)]
pub(crate) fn is_bound_by_required_init<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
) -> bool {
    class.iter_mro(db, None).any(|base| {
        base.into_class()
            .and_then(|base| base.class_literal(db).as_static())
            .is_some_and(|base| holds_promise(db, base))
    })
}

/// the `__init__` or `__new__` `class` defines for itself with the marker on it
///
/// a marked function defined elsewhere and bound in the class body (`__init__ = make`) is
/// reported where it is defined, as a marker on something other than a constructor, so it
/// makes no promise here either
///
/// read off the class body's own symbols rather than through a specialization of the class:
/// variance inference asks this of every generic class, and a specialized member's type is
/// built from the variance being inferred
fn marked_constructor<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
) -> Option<FunctionType<'db>> {
    let body_scope = class.body_scope(db);
    ["__init__", "__new__"].into_iter().find_map(|name| {
        match class_member(db, body_scope, name).inner.place.raw_type() {
            Some(Type::FunctionLiteral(function))
                if function.has_known_decorator(db, FunctionDecorators::REQUIRED_INIT)
                    && function.definition(db).scope(db) == body_scope =>
            {
                Some(function)
            }
            _ => None,
        }
    })
}

/// the ways a class is built: what a call is checked against through the metaclass
/// `__call__`, and what it is checked against downstream of a `__call__` that returns the
/// instance, by `__new__` and `__init__`. without a metaclass `__call__` the two are the
/// same constructor
///
/// each is read with the class's own type parameters fixed rather than solved: a subclass is
/// built through `type[...]` of whatever it was specialized as, so its constructor has to take
/// the promised arguments at every specialization, not at one a call could pick for it
struct Constructor<'db> {
    through_metaclass: CallableTypes<'db>,
    downstream: CallableTypes<'db>,
}

impl<'db> Constructor<'db> {
    fn of(db: &'db dyn Db, class: ClassType<'db>) -> Self {
        Self::with_receiver(db, class, Type::from(class))
    }

    /// the constructor of `class` with `Self` bound to the instance of `receiver`
    fn with_receiver(db: &'db dyn Db, class: ClassType<'db>, receiver: Type<'db>) -> Self {
        let literal = class.class_literal(db).as_static();
        let fixed = |constructor: CallableTypes<'db>| match literal
            .and_then(|literal| literal.generic_context(db))
        {
            Some(context) => with_type_parameters_fixed(db, constructor, context),
            None => constructor,
        };
        Self {
            through_metaclass: fixed(class.into_callable_with_receiver(db, receiver)),
            downstream: fixed(class.into_new_and_init_callable(db, receiver)),
        }
    }

    /// whether a metaclass `__call__` that returns the instance stands ahead of `__new__` and
    /// `__init__`, so that a call is checked against both
    fn forwards_downstream(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        class: ClassType<'db>,
    ) -> bool {
        if self.through_metaclass == self.downstream {
            return false;
        }
        let instance = Type::instance(db, env, class);
        self.through_metaclass
            .signatures(db)
            .any(|signature| signature.return_ty.is_assignable_to(db, env, instance))
    }

    /// the view of the constructor `view` names
    fn view(&self, view: View) -> &CallableTypes<'db> {
        match view {
            View::ThroughMetaclass => &self.through_metaclass,
            View::Downstream => &self.downstream,
        }
    }
}

/// one of the two ways [`Constructor`] reads a class as built
#[derive(Clone, Copy)]
enum View {
    ThroughMetaclass,
    Downstream,
}

/// the single signature `constructor` has, if it has only the one
fn single_signature<'db>(
    db: &'db dyn Db,
    constructor: &CallableTypes<'db>,
) -> Option<&'db Signature<'db>> {
    let mut signatures = constructor.signatures(db);
    let signature = signatures.next()?;
    signatures.next().is_none().then_some(signature)
}

/// `constructor` with the variables of `class_context` removed from the generic context of each
/// of its signatures, so that an assignability check holds them fixed: the variables a
/// signature binds itself (`def __init__[U](self, u: U)`) stay its own
fn with_type_parameters_fixed<'db>(
    db: &'db dyn Db,
    constructor: CallableTypes<'db>,
    class_context: GenericContext<'db>,
) -> CallableTypes<'db> {
    let class_variables: FxHashSet<_> = class_context.variables(db).collect();
    constructor.map(|callable| {
        let overloads = callable.signatures(db).overloads.iter().map(|signature| {
            let mut signature = signature.clone();
            signature.generic_context = signature.generic_context.and_then(|context| {
                context.retaining(db, |variable| !class_variables.contains(&variable))
            });
            signature
        });
        CallableType::new(
            db,
            CallableSignature::from_overloads(overloads),
            callable.kind(db),
        )
    })
}

/// why a subclass that inherits a promise's constructor unchanged can't be built with its
/// arguments: the view of the constructor that breaks, and the parameter it breaks at where one
/// can be named
struct Unkeepable {
    view: View,
    parameter: Option<Name>,
}

/// why a subclass that inherits `class`'s constructor unchanged can't be built with the
/// arguments it promises, if it can't
///
/// the constructor is read twice, with `Self` bound to `class` itself and with `Self` bound to a
/// stand-in for any subclass of it. a `Self` a parameter takes narrows with the subclass
/// (`other: Self`, `children: list[Self]`), so no class below can take what the promise does,
/// and the promise is broken by the class that makes it, not by them. a `Self` that only widens
/// (`visit: Callable[[Self], None]`) or is only returned leaves every argument the promise takes
/// still accepted, and the promise stands
fn unkeepable_promise<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
) -> Option<Unkeepable> {
    let own = class.identity_specialization(db);
    let Type::TypeVar(stand_in) = class.variance_receiver(db, env) else {
        return None;
    };
    let promised = Constructor::of(db, own);
    let inherited = Constructor::with_receiver(
        db,
        own,
        SubclassOfType::from(db, env, SubclassOfInner::TypeVar(stand_in)),
    );
    let forwards = promised.forwards_downstream(db, env, own);
    let view = [View::ThroughMetaclass, View::Downstream]
        .into_iter()
        .filter(|view| matches!(view, View::ThroughMetaclass) || forwards)
        .find(|&view| {
            !inherited.view(view).to_type(db, env).is_assignable_to(
                db,
                env,
                promised.view(view).to_type(db, env),
            )
        })?;
    let parameter = single_signature(db, inherited.view(view))
        .zip(single_signature(db, promised.view(view)))
        .and_then(|(inherited, promised)| {
            promised.parameters().iter().find_map(|promised| {
                let name = promised.name()?;
                let inherited = inherited
                    .parameters()
                    .iter()
                    .find(|inherited| inherited.name() == Some(name))?;
                (!promised
                    .annotated_type()
                    .is_assignable_to(db, env, inherited.annotated_type()))
                .then(|| name.clone())
            })
        });
    Some(Unkeepable { view, parameter })
}

/// whether the promise `class` makes binds the classes below it: it makes one, and the promise
/// can be kept, so it isn't reported where it is made
///
/// only a class that makes the promise reads its constructor here, so the classes variance
/// inference asks this of without a marker stay as cheap as [`makes_required_init`]
#[salsa::tracked(returns(copy), cycle_initial=|_, _, _, _| false, heap_size=ruff_memory_usage::heap_size)]
fn holds_promise<'db>(db: &'db dyn Db, class: StaticClassLiteral<'db>) -> bool {
    if !makes_required_init(db, class) {
        return false;
    }
    let env = &ProgramEnvironment::from_file(class.program_file(db));
    !constructor_is_unknown(db, env, class.identity_specialization(db))
        && unkeepable_promise(db, env, class).is_none()
}

/// whether what `class` is built with can't be known: a dynamic class stands in its MRO ahead
/// of both the class its `__init__` comes from and the class its `__new__` does, so it may
/// supply either, or its metaclass is dynamic and may supply any `__call__`
///
/// where only one of the two is found ahead of a dynamic class, the constructor is read as
/// that one alone: the other may only refuse more of what a call passes, so the one that is
/// known has to keep the promise all the same
fn constructor_is_unknown<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: ClassType<'db>,
) -> bool {
    if class.metaclass(db).is_dynamic() {
        return true;
    }
    let mut init_found = false;
    let mut new_found = false;
    for base in class.iter_mro(db) {
        match base {
            ClassBase::Class(base) => {
                let defines = |name| {
                    base.own_class_member(db, env, None, name)
                        .inner
                        .place
                        .raw_type()
                        .is_some()
                };
                init_found |= defines("__init__");
                new_found |= defines("__new__");
                if init_found && new_found {
                    return false;
                }
            }
            ClassBase::Any | ClassBase::Dynamic(_) | ClassBase::Divergent(_) => {
                return !init_found && !new_found;
            }
            _ => {}
        }
    }
    false
}

/// report `class` when it can't be built with the arguments of an ancestor that makes the
/// promise, against the nearest such ancestor it fails, and the marker on `class` itself where
/// no promise about its constructor can be kept
///
/// each ancestor that makes the promise is asked separately: under multiple inheritance two of
/// them may sit on different branches of the MRO, and one being satisfied says nothing about the
/// other
pub(super) fn check_class<'db>(
    context: &InferContext<'db, '_>,
    class: StaticClassLiteral<'db>,
    class_node: &ast::StmtClassDef,
) {
    let db = context.db();
    let env = context.program_environment();
    check_marker_placement(context, class, class_node);

    // most classes are bound by no promise, and reading what one is built with is costly
    if !is_bound_by_required_init(db, class) {
        return;
    }
    let own = class.identity_specialization(db);
    if constructor_is_unknown(db, env, own) {
        return;
    }
    let own_constructor = Constructor::of(db, own);
    let own_forwards = own_constructor.forwards_downstream(db, env, own);
    for base in own.iter_mro(db).skip(1) {
        let ClassBase::Class(base) = base else {
            continue;
        };
        let Some(base_literal) = base.class_literal(db).as_static() else {
            continue;
        };
        // a promise that can't be held is reported once, where it is made, by
        // `check_marker_placement`
        if !holds_promise(db, base_literal) {
            continue;
        }
        let base_constructor = Constructor::of(db, base);
        let accepts_promise = |view: View| {
            own_constructor
                .view(view)
                .to_type(db, env)
                .is_assignable_to(db, env, base_constructor.view(view).to_type(db, env))
        };
        let broken = if !accepts_promise(View::ThroughMetaclass) {
            View::ThroughMetaclass
        } else if own_forwards && !accepts_promise(View::Downstream) {
            View::Downstream
        } else {
            continue;
        };
        let own_view = own_constructor.view(broken);
        let base_view = base_constructor.view(broken);
        let Some(builder) =
            context.report_lint(&INCOMPATIBLE_CONSTRUCTOR_OVERRIDE, class_node.name.range())
        else {
            return;
        };
        let mut diagnostic = builder.into_diagnostic(format_args!(
            "`{}` can't be built with the arguments `{}` requires every subclass to take",
            class.name(db),
            base.name(db),
        ));
        annotate_promise(db, &mut diagnostic, base, base_literal);
        annotate_own_constructor(context, &mut diagnostic, own, class);
        // a field is the declaration that decides a constructor parameter only where the
        // constructor is synthesized from the fields
        if class.is_dataclass_like(db)
            && let (Some(own_signature), Some(base_signature)) = (
                single_signature(db, own_view),
                single_signature(db, base_view),
            )
        {
            annotate_offending_fields(
                context,
                &mut diagnostic,
                class,
                own_signature,
                base_signature,
            );
        }
        // behind a metaclass `__call__` that hands on to the class, the view that broke the
        // promise is the one a reader has to see
        let behind = match broken {
            View::ThroughMetaclass => "",
            View::Downstream => " behind its metaclass `__call__`",
        };
        diagnostic.info(format_args!(
            "`{}` is built{behind} as `{}`",
            base.name(db),
            base_view.to_type(db, env).display(db, env),
        ));
        diagnostic.info(format_args!(
            "`{}` is built{behind} as `{}`",
            class.name(db),
            own_view.to_type(db, env).display(db, env),
        ));
        return;
    }
}

/// report the marker on a class that can't make the promise (see [`unbindable_kind`]), or
/// whose promise binds nothing because what it is built with can't be known
fn check_marker_placement<'db>(
    context: &InferContext<'db, '_>,
    class: StaticClassLiteral<'db>,
    class_node: &ast::StmtClassDef,
) {
    let db = context.db();
    if !is_marked(db, class) {
        return;
    }
    let Some(kind) = unbindable_kind(db, class) else {
        let env = context.program_environment();
        let own = class.identity_specialization(db);
        if constructor_is_unknown(db, env, own) {
            if let Some(builder) =
                context.report_lint(&INVALID_REQUIRED_INIT, class_node.name.range())
            {
                let mut diagnostic = builder.into_diagnostic(format_args!(
                    "`{}` can't promise what its subclasses are built with, because what it \
                     is built with isn't known",
                    class.name(db),
                ));
                diagnostic.info(
                    "a base or metaclass whose type is only known at runtime may supply its \
                     constructor",
                );
            }
            return;
        }
        if let Some(unkeepable) = unkeepable_promise(db, env, class)
            && let Some(builder) =
                context.report_lint(&INVALID_REQUIRED_INIT, class_node.name.range())
        {
            let mut diagnostic = builder.into_diagnostic(format_args!(
                "`{}` can't promise what its subclasses are built with, because a subclass \
                 that inherits its constructor can't take its arguments",
                class.name(db),
            ));
            if let Some(parameter) = &unkeepable.parameter {
                diagnostic.info(format_args!(
                    "`{parameter}` takes `Self`, which is each subclass's own type, so a \
                     subclass takes only its own instances where the promise takes any \
                     instance of `{}`",
                    class.name(db),
                ));
            }
            let behind = match unkeepable.view {
                View::ThroughMetaclass => "",
                View::Downstream => " behind its metaclass `__call__`",
            };
            diagnostic.info(format_args!(
                "`{}` is built{behind} as `{}`",
                class.name(db),
                Constructor::of(db, own)
                    .view(unkeepable.view)
                    .to_type(db, env)
                    .display(db, env),
            ));
            diagnostic.help(
                "a parameter whose type doesn't narrow with `Self` takes the same arguments in \
                 every subclass",
            );
        }
        return;
    };
    if let Some(builder) = context.report_lint(&INVALID_REQUIRED_INIT, class_node.name.range()) {
        let mut diagnostic = builder.into_diagnostic(format_args!(
            "`{}` is {kind}, which can't promise what its subclasses are built with",
            class.name(db),
        ));
        diagnostic.info(
            "`@required_init` binds the classes that inherit a constructor, and these aren't \
             built through `type[...]` of the class they inherit from",
        );
    }
}

/// point at what makes the promise: the marked constructor, or the class's header when the
/// class itself is marked
fn annotate_promise<'db>(
    db: &'db dyn Db,
    diagnostic: &mut Diagnostic,
    base: ClassType<'db>,
    base_literal: StaticClassLiteral<'db>,
) {
    let span = match marked_constructor(db, base_literal) {
        Some(function) => function.spans(db).signature,
        None => base_literal.header_span(db),
    };
    diagnostic.annotate(Annotation::secondary(span).message(format_args!(
        "`{}` promises its subclasses take its arguments",
        base.name(db)
    )));
}

/// point at a constructor the class defines for itself, which is where the arguments it takes
/// were decided
///
/// a function defined in another file and bound in the class body (`__init__ = imported`) has
/// no span in the file being checked, so only one defined in this file is pointed at
fn annotate_own_constructor<'db>(
    context: &InferContext<'db, '_>,
    diagnostic: &mut Diagnostic,
    own: ClassType<'db>,
    class: StaticClassLiteral<'db>,
) {
    let db = context.db();
    let env = context.program_environment();
    for name in ["__init__", "__new__"] {
        if let Some(Type::FunctionLiteral(function)) = own
            .own_class_member(db, env, None, name)
            .inner
            .place
            .raw_type()
            && function.definition(db).program_file(db) == class.program_file(db)
        {
            diagnostic.annotate(Annotation::secondary(function.spans(db).signature).message(
                format_args!("`{}`'s `{name}` is defined here", class.name(db)),
            ));
        }
    }
}

/// point at each field in the class's own body that decides a parameter the promise is broken
/// by: one the class's constructor takes a narrower type for, takes and the promised
/// constructor doesn't but requires all the same, or doesn't take at all
///
/// this only says *where*; whether the promise is broken was decided on the whole constructor.
/// a dataclass synthesizes its constructor from its fields, so the field is the declaration
/// that says what the constructor takes, and it is the one a reader has to change
fn annotate_offending_fields<'db>(
    context: &InferContext<'db, '_>,
    diagnostic: &mut Diagnostic,
    class: StaticClassLiteral<'db>,
    own_signature: &Signature<'db>,
    base_signature: &Signature<'db>,
) {
    let db = context.db();
    let env = context.program_environment();
    let own_parameters = own_signature.parameters();
    let base_parameters = base_signature.parameters();
    let takes_any_keyword = own_parameters.iter().any(Parameter::is_keyword_variadic);

    let mut offending: Vec<(Name, String)> = Vec::new();
    let mut seen: FxHashSet<Name> = FxHashSet::default();
    for parameter in own_parameters {
        if parameter.is_variadic() || parameter.is_keyword_variadic() {
            continue;
        }
        let Some(name) = parameter.name() else {
            continue;
        };
        seen.insert(name.clone());
        let promised = base_parameters
            .iter()
            .find(|promised| promised.name() == Some(name));
        match promised {
            Some(promised)
                if !promised.annotated_type().is_assignable_to(
                    db,
                    env,
                    parameter.annotated_type(),
                ) =>
            {
                offending.push((
                    name.clone(),
                    format!(
                        "takes `{}` where `{}` is promised",
                        parameter.annotated_type().display(db, env),
                        promised.annotated_type().display(db, env),
                    ),
                ));
            }
            None if !parameter.has_default() => {
                offending.push((
                    name.clone(),
                    "requires an argument the promised constructor doesn't take".to_owned(),
                ));
            }
            _ => {}
        }
    }
    if !takes_any_keyword {
        for promised in base_parameters {
            if promised.is_variadic() || promised.is_keyword_variadic() {
                continue;
            }
            if let Some(name) = promised.name()
                && !seen.contains(name)
            {
                offending.push((
                    name.clone(),
                    "isn't taken by this class's constructor".to_owned(),
                ));
            }
        }
    }

    let index = semantic_index(db, class.program_file(db));
    let body_scope = class.body_scope(db).file_scope_id(db);
    let place_table = index.place_table(body_scope);
    let use_def_map = index.use_def_map(db, body_scope);
    for (name, message) in offending {
        let Some(symbol_id) = place_table.symbol_id(name.as_str()) else {
            continue;
        };
        let range = use_def_map
            .end_of_scope_symbol_declarations(symbol_id)
            .find_map(
                |declaration| match declaration.declaration.definition()?.kind(db) {
                    DefinitionKind::AnnotatedAssignment(assignment) => {
                        Some(assignment.target(context.module()).range())
                    }
                    _ => None,
                },
            );
        if let Some(range) = range {
            diagnostic.annotate(
                context
                    .secondary(range)
                    .message(format_args!("`{name}` {message}")),
            );
        }
    }
}
