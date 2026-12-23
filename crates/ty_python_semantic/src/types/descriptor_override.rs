//! basedpython: a `__get__` a subclass has where a base has none
//!
//! python looks `__get__` up on the class of a value stored in a class, and where it finds one,
//! reading the attribute gives what `__get__` returns. a class without one is read as itself, so a
//! subclass that adds a `__get__` changes what code typed against the base reads
//!
//! ```python
//! class A: ...
//!
//! class B(A):
//!     def __get__(self, instance: object, owner: type) -> int: ...
//!
//! class C:
//!     a: A = B()
//!
//! C().a  # an `A` by its declaration, but `B.__get__` answers it with an `int`
//! ```
//!
//! so every class has a `__get__`, and one that defines none has the one that returns the value
//! itself. a `__get__` over it is held to what it promises: it takes a read through any instance
//! and through the class, and returns a value of the base's type
//!
//! a class is a value too, whose `__get__` is its metaclass's. so a metaclass with one is held to
//! the bases whose metaclass has none, for an attribute typed `type[A]`
//!
//! `object` is left out. every value is an `object`, so no return can be wrong, and holding a
//! `__get__` to every receiver there would forbid one that names the class it is read from

use ruff_db::diagnostic::Annotation;
use ruff_text_size::{Ranged, TextRange};
use ty_python_core::definition::Definition;
use ty_python_core::{place_table, use_def_map};

use super::class::{ClassType, KnownClass, StaticClassLiteral};
use super::class_base::ClassBase;
use super::context::InferContext;
use super::diagnostic::INVALID_DESCRIPTOR_OVERRIDE;
use super::overrides::symbol_definition;
use super::signatures::Signature;
use super::subclass_of::SubclassOfType;
use super::typevar::TypeVarBoundOrConstraints;
use super::{MemberLookupPolicy, Type};
use crate::{Db, ProgramEnvironment};

const GET: &str = "__get__";

/// report the `__get__` of `class`, or of its metaclass, where an ancestor has none, and reading a
/// value of `class`, or `class` itself, doesn't give what an attribute typed as the ancestor does
pub(crate) fn check_descriptor_override<'db>(
    context: &InferContext<'db, '_>,
    class: StaticClassLiteral<'db>,
) {
    if !context.is_lint_enabled(&INVALID_DESCRIPTOR_OVERRIDE) {
        return;
    }
    let db = context.db();
    let env = context.program_environment();
    let class_type = class.identity_specialization(db);
    for stored in [Stored::Instance, Stored::Class] {
        if stored.has_get(db, env, class_type)
            && let Some((ancestor, wrong)) = first_wrong(db, env, stored, class_type)
        {
            report(context, class, stored, ancestor, &wrong);
        }
    }
}

/// the nearest ancestor `class`'s `__get__` is wrong for
///
/// an ancestor is reached through another that has a `__get__` of its own, `B` in
/// `class C(B)`, `class B(A)`. where `B` is wrong for `A`, `B` is what is reported, and where it
/// is right, a `C.__get__` that isn't is a wrong override of `B`'s. that leaves a `B` whose answer
/// is dynamic, which anything overrides
fn first_wrong<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    stored: Stored,
    class: ClassType<'db>,
) -> Option<(ClassType<'db>, Wrong<'db>)> {
    let mro = classes_of(db, class);
    let ancestors = mro.get(1..)?;
    ancestors.iter().find_map(|ancestor| {
        if ancestor.is_object(db) || stored.has_get(db, env, *ancestor) {
            return None;
        }
        let wrong = stored.wrong(db, env, class, *ancestor)?;
        let answered = ancestors.iter().any(|between| {
            between != ancestor
                && stored.has_get(db, env, *between)
                && specialization_in(db, *between, *ancestor).is_some()
                && (stored.wrong(db, env, *between, *ancestor).is_some()
                    || !stored.may_be_overridden_wrongly(db, env, *between, *ancestor))
        });
        (!answered).then_some((*ancestor, wrong))
    })
}

fn report<'db>(
    context: &InferContext<'db, '_>,
    class: StaticClassLiteral<'db>,
    stored: Stored,
    ancestor: ClassType<'db>,
    wrong: &Wrong<'db>,
) {
    let db = context.db();
    let env = context.program_environment();
    let Wrong {
        read,
        expected,
        returns,
        overload,
    } = *wrong;

    let range = match stored {
        Stored::Instance => own_range(context, class, overload),
        Stored::Class => None,
    }
    .unwrap_or_else(|| class.header_range(db));
    let Some(builder) = context.report_lint(&INVALID_DESCRIPTOR_OVERRIDE, range) else {
        return;
    };

    let class_name = class.name(db);
    let ancestor_name = ancestor.name(db);
    let expected_display = expected.display(db, env);
    let get = match stored {
        Stored::Instance => format!("`{class_name}.{GET}`"),
        Stored::Class => format!("the `{GET}` of `{class_name}`'s metaclass"),
    };
    let mut diagnostic = match returns {
        None => builder.into_diagnostic(format_args!(
            "{get} does not accept every read through {}",
            if read.instance.is_none(db) {
                "a class, which passes `None` as the instance"
            } else {
                "an instance"
            },
        )),
        Some(found) => {
            let through = read.describe(db, env);
            let mut diagnostic = builder.into_diagnostic(format_args!(
                "{get} returns `{}`{through}, which is not assignable to `{expected_display}`",
                found.display(db, env),
            ));
            found
                .assignability_error_context(db, env, expected)
                .attach_to(db, env, &mut diagnostic);
            diagnostic
        }
    };
    let (without, value) = match stored {
        Stored::Instance => (
            format!("`{ancestor_name}` has no `{GET}`"),
            format!("a value of class `{class_name}`"),
        ),
        Stored::Class => (
            format!("the metaclass of `{ancestor_name}` has no `{GET}`"),
            format!("the class `{class_name}`"),
        ),
    };
    diagnostic.annotate(
        Annotation::secondary(ancestor.class_literal(db).header_span(db)).message(without),
    );
    diagnostic.info(format_args!(
        "reading a class attribute typed `{expected_display}` gives the value it holds, but for \
         {value} it gives what `{GET}` returns",
    ));
}

/// where the class body defines its `__get__`, or `overload` where that is one of its overloads.
/// `None` where the class has it from a base, or defines it in more than one branch
fn own_range<'db>(
    context: &InferContext<'db, '_>,
    class: StaticClassLiteral<'db>,
    overload: Option<Definition<'db>>,
) -> Option<TextRange> {
    let db = context.db();
    let scope = class.body_scope(db);
    let symbol = place_table(db, scope).symbol_id(GET)?;
    let mut bindings = use_def_map(db, scope)
        .end_of_scope_symbol_bindings(symbol)
        .filter_map(|binding| binding.binding.definition());
    let definition = match overload.filter(|overload| overload.scope(db) == scope) {
        Some(overload) => overload,
        None => match (bindings.next(), bindings.next()) {
            (Some(only), None) => only,
            (Some(_), Some(_)) => return None,
            (None, _) => symbol_definition(db, scope, symbol)?,
        },
    };
    Some(definition.focus_range(db, context.module()).range())
}

fn classes_of<'db>(db: &'db dyn Db, class: ClassType<'db>) -> Vec<ClassType<'db>> {
    class
        .iter_mro(db)
        .filter_map(ClassBase::into_class)
        .collect()
}

/// `ancestor` as `class` inherits it: for `class B(A[int])`, `A[int]`
fn specialization_in<'db>(
    db: &'db dyn Db,
    class: ClassType<'db>,
    ancestor: ClassType<'db>,
) -> Option<ClassType<'db>> {
    class
        .iter_mro(db)
        .filter_map(ClassBase::into_class)
        .find(|class| class.class_literal(db) == ancestor.class_literal(db))
}

/// what a class attribute holds
#[derive(Clone, Copy)]
enum Stored {
    /// an instance of the class, whose `__get__` is the class's
    Instance,
    /// the class itself, whose `__get__` is its metaclass's
    Class,
}

impl Stored {
    fn typed_as<'db>(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        class: ClassType<'db>,
    ) -> Type<'db> {
        match self {
            Self::Instance => Type::instance(db, env, class),
            Self::Class => SubclassOfType::from(db, env, class),
        }
    }

    /// the `__get__` python calls with the value, or may: a dynamic base may have one
    fn get<'db>(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        class: ClassType<'db>,
    ) -> Option<Type<'db>> {
        self.typed_as(db, env, class)
            .class_member_with_policy(db, env, GET, MemberLookupPolicy::NO_INSTANCE_FALLBACK)
            .place
            .ignore_possibly_undefined()
    }

    fn has_get<'db>(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        class: ClassType<'db>,
    ) -> bool {
        self.get(db, env, class).is_some()
    }

    /// how the `__get__` of a value of `class` fails to answer as `ancestor`, which has none
    ///
    /// the reads its overloads name come before a read through any instance and one through the
    /// class. an instance typed `object` is answered by the overload that takes any, where one of
    /// the class an earlier overload names is answered by that one
    fn wrong<'db>(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        class: ClassType<'db>,
        ancestor: ClassType<'db>,
    ) -> Option<Wrong<'db>> {
        let value = self.typed_as(db, env, class);
        let expected = self.typed_as(db, env, ancestor);

        let callables = self
            .get(db, env, class)
            .and_then(|get| get.try_upcast_to_callable(db, env));
        for callable in callables.iter().flat_map(|callables| callables.iter()) {
            let overloads = callable.signatures(db);
            if overloads.iter().len() < 2 {
                continue;
            }
            for overload in overloads {
                let Some(read) = Read::named_by(db, env, overload, value) else {
                    continue;
                };
                for (value, expected) in self.receivers(db, env, overload, value, ancestor) {
                    if let Answer::Returns(returned) = read.answer(db, env, value)
                        && !returned.is_assignable_to(db, env, expected)
                    {
                        return Some(Wrong {
                            read,
                            expected,
                            returns: Some(returned),
                            overload: overload.definition(),
                        });
                    }
                }
            }
        }

        [Read::through_any(db, env), Read::through_class(db, env)]
            .into_iter()
            .find_map(|read| {
                let returns = match read.answer(db, env, value) {
                    Answer::Itself => return None,
                    Answer::Rejects => None,
                    Answer::Returns(returned) if returned.is_assignable_to(db, env, expected) => {
                        return None;
                    }
                    Answer::Returns(returned) => Some(returned),
                };
                Some(Wrong {
                    read,
                    expected,
                    returns,
                    overload: None,
                })
            })
    }

    /// the values `overload` is for, each with the type its read is to give
    ///
    /// an overload whose `self` is a `Box[int]` is for that, and answers for the `Base[int]` it
    /// is. any other is for `value`
    fn receivers<'db>(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        overload: &Signature<'db>,
        value: Type<'db>,
        ancestor: ClassType<'db>,
    ) -> Vec<(Type<'db>, Type<'db>)> {
        let named = parameter_type(db, env, overload, 0, value)
            .filter(|named| *named != value)
            .map_or(value, |named| named.top_materialization(db, env));
        let named = match named {
            Type::Union(union) => union.elements(db).to_vec(),
            named => vec![named],
        };
        named
            .into_iter()
            .map(|named| {
                let class = match named {
                    Type::SubclassOf(subclass_of) => subclass_of.subclass_of().into_class(db, env),
                    named => named.nominal_class(db, env),
                };
                class
                    .and_then(|class| specialization_in(db, class, ancestor))
                    .map_or_else(
                        || (value, self.typed_as(db, env, ancestor)),
                        |ancestor| (named, self.typed_as(db, env, ancestor)),
                    )
            })
            .collect()
    }

    /// whether an override of the `__get__` of `class` may return something that is no `ancestor`,
    /// as anything overrides one that returns `Any`
    fn may_be_overridden_wrongly<'db>(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        class: ClassType<'db>,
        ancestor: ClassType<'db>,
    ) -> bool {
        let value = self.typed_as(db, env, class);
        let expected = self.typed_as(db, env, ancestor);
        [Read::through_any(db, env), Read::through_class(db, env)]
            .into_iter()
            .any(|read| match read.answer(db, env, value) {
                // a `__get__` only a dynamic base may have
                Answer::Itself => true,
                Answer::Rejects => false,
                Answer::Returns(returned) => !returned
                    .top_materialization(db, env)
                    .is_assignable_to(db, env, expected),
            })
    }
}

/// the type the positional parameter at `index` takes, where it has an annotation
///
/// a type variable of the overload itself is its bound: `instance: M` with `M: Model` takes any
/// `Model`. `Self` is `value`
fn parameter_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    overload: &Signature<'db>,
    index: usize,
    value: Type<'db>,
) -> Option<Type<'db>> {
    let annotated = overload
        .parameters()
        .get_positional(index)?
        .annotated_type();
    let widest = overload.generic_context.map_or(annotated, |context| {
        let bounds: Vec<_> = context
            .variables(db)
            .map(|variable| {
                let typevar = variable.typevar(db);
                if typevar.is_self(db) {
                    return value;
                }
                match typevar.bound_or_constraints(db, env) {
                    Some(TypeVarBoundOrConstraints::UpperBound(bound)) => bound,
                    Some(TypeVarBoundOrConstraints::Constraints(constraints)) => {
                        constraints.as_type(db, env)
                    }
                    None => Type::object(),
                }
            })
            .collect();
        annotated.apply_specialization(db, context.specialize(db, bounds))
    });
    Some(widest)
}

/// how a value stored in a class is read: what python passes its `__get__`
#[derive(Clone, Copy)]
struct Read<'db> {
    /// what the attribute is read through, `None` for a class
    instance: Type<'db>,
    owner: Type<'db>,
}

impl<'db> Read<'db> {
    /// `C().a`, for an instance of any class
    fn through_any(db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Self {
        Self {
            instance: Type::object(),
            owner: KnownClass::Type.to_instance(db, env),
        }
    }

    /// `C.a`
    fn through_class(db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Self {
        Self {
            instance: Type::none(db, env),
            owner: KnownClass::Type.to_instance(db, env),
        }
    }

    /// the read `overload` says it takes, or `None` where that is no read, as python always passes
    /// a class for the owner
    fn named_by(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        overload: &Signature<'db>,
        value: Type<'db>,
    ) -> Option<Self> {
        let any = Self::through_any(db, env);
        // `list[Any]` takes every list, and is read through as any of them
        let widest = |index| {
            parameter_type(db, env, overload, index, value)
                .map(|ty| ty.top_materialization(db, env))
        };
        let instance = widest(1).unwrap_or(any.instance);
        let owner = match widest(2) {
            Some(owner) if owner.is_disjoint_from(db, env, any.owner) => return None,
            Some(owner) if !any.owner.is_assignable_to(db, env, owner) => owner,
            _ => any.owner,
        };
        Some(Self { instance, owner })
    }

    fn answer(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        value: Type<'db>,
    ) -> Answer<'db> {
        let instance = (!self.instance.is_none(db)).then_some(self.instance);
        match value.try_call_dunder_get(db, env, instance, self.owner) {
            Ok(Some(result)) => Answer::Returns(result.return_type),
            Ok(None) => Answer::Itself,
            Err(_) => Answer::Rejects,
        }
    }

    /// ` for a read through ...`, or nothing for one through any instance
    fn describe(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> String {
        let any = Self::through_any(db, env);
        let through = if self.instance.is_none(db) {
            " for a read through a class".to_string()
        } else if self.instance.is_object() {
            String::new()
        } else {
            format!(" for a read through `{}`", self.instance.display(db, env))
        };
        if self.owner == any.owner {
            through
        } else if through.is_empty() {
            format!(
                " for a read with the owner `{}`",
                self.owner.display(db, env)
            )
        } else {
            format!("{through} with the owner `{}`", self.owner.display(db, env))
        }
    }
}

/// what a read gives
enum Answer<'db> {
    /// the value, which has no `__get__`
    Itself,
    /// what `__get__` returns
    Returns(Type<'db>),
    /// an error: `__get__` can't be called for the read
    Rejects,
}

/// a read that doesn't give what an attribute typed as the ancestor does
struct Wrong<'db> {
    read: Read<'db>,
    /// what it is to give
    expected: Type<'db>,
    /// what `__get__` returns for it, or `None` where it can't be called for it
    returns: Option<Type<'db>>,
    /// the overload that returns it, where `__get__` has several
    overload: Option<Definition<'db>>,
}
